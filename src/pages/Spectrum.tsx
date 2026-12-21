import { useEffect, useMemo, useRef, useState } from "react";
import type { LineSeriesOption, ScatterSeriesOption } from "echarts/charts";
import {
    Activity,
    Radio,
    RotateCcw,
    Search,
    Layers,
    Waves,
    Tag,
    TrendingUp,
} from "lucide-react";
import { DeckShare } from "./DeckShare";
import { bandOf } from "./channelStats";
import { useBeaconCapture } from "../hooks/useBeaconCapture";
import { EChart, type AetherChartOption, type ChartClickPayload } from "../components/ui/EChart";
import { WaterfallCanvas } from "../components/ui/WaterfallCanvas";
import { ApInspectorPanel, SecurityBadge } from "../components/spectrum/ApInspectorPanel";
import { getSignalQuality } from "../components/ui/SignalMeter";
import {
    BAND_AXES,
    SPECTRUM_CEIL_DBM,
    SPECTRUM_FLOOR_DBM,
    buildOfdmArch,
    channelToFreqApprox,
    colorForBssid,
    getApGeometry,
    ofdmMaskGain,
    synthesizeRfSweep,
    type RfBand,
} from "../utils/rfSpectrum";
import { cn } from "../components/ui/tooltip";

function formatRateBytes(bps: number): string {
    if (bps < 1024) return `${bps} B/s`;
    if (bps < 1024 * 1024) return `${(bps / 1024).toFixed(1)} KB/s`;
    return `${(bps / (1024 * 1024)).toFixed(2)} MB/s`;
}

export function Spectrum() {
    const {
        beacons,
        apRssiHistory,
        spectrumBins,
        spectrumSweepId,
        isCapturing,
        selectedInterface,
        channelLock,
        setChannelLock,
        rawPacketsPerSec,
        rawBytesPerSec,
        frameBreakdown,
    } = useBeaconCapture();

    const [band, setBand] = useState<RfBand>("2.4");
    const [selectedBssid, setSelectedBssid] = useState<string | null>(null);
    const [soloMode, setSoloMode] = useState(false);
    const [listFilter, setListFilter] = useState("");

    // Analyzer layer toggles
    const [showArches, setShowArches] = useState(true);
    const [showPeakLabels, setShowPeakLabels] = useState(true);
    const [showLiveTrace, setShowLiveTrace] = useState(true);
    const [showMaxHold, setShowMaxHold] = useState(true);
    const [showWaterfall, setShowWaterfall] = useState(true);
    const [waterfallResetToken, setWaterfallResetToken] = useState(0);

    // Persistent Max-Hold high-water-mark per band
    const maxHoldRef = useRef<Float32Array | null>(null);
    const maxHoldBandRef = useRef<RfBand>(band);

    const allBeacons = useMemo(() => Array.from(beacons.values()), [beacons]);

    const bandCounts = useMemo(() => {
        let g24 = 0;
        let g5 = 0;
        let g6 = 0;
        for (const b of allBeacons) {
            const bandName = bandOf(b.frequency_mhz);
            if (bandName === "2.4") g24++;
            else if (bandName === "5") g5++;
            else if (bandName === "6") g6++;
        }
        return { "2.4": g24, "5": g5, "6": g6 };
    }, [allBeacons]);

    const bandBeacons = useMemo(
        () =>
            allBeacons
                .filter((b) => bandOf(b.frequency_mhz) === band && b.channel > 0)
                .sort((a, b) => b.rssi - a.rssi),
        [allBeacons, band]
    );

    const filteredSidebarBeacons = useMemo(() => {
        const q = listFilter.trim().toLowerCase();
        if (!q) return bandBeacons;
        return bandBeacons.filter(
            (b) =>
                b.ssid.toLowerCase().includes(q) ||
                b.bssid.toLowerCase().includes(q) ||
                String(b.channel) === q
        );
    }, [bandBeacons, listFilter]);

    const selectedAp = useMemo(
        () => bandBeacons.find((b) => b.bssid === selectedBssid) ?? null,
        [bandBeacons, selectedBssid]
    );

    // Reset solo mode if selected AP disappears
    useEffect(() => {
        if (!selectedAp && soloMode) setSoloMode(false);
    }, [selectedAp, soloMode]);

    // Synthesize continuous RF Power Spectral Density sweep from ALL raw packets + APs
    const rfSweep = useMemo(() => {
        return synthesizeRfSweep(
            band,
            spectrumBins,
            bandBeacons,
            Date.now(),
            spectrumSweepId,
            isCapturing
        );
    }, [band, spectrumBins, bandBeacons, spectrumSweepId, isCapturing]);

    // Maintain Max-Hold envelope across sweeps
    const maxHoldPoints = useMemo<[number, number][]>(() => {
        const cfg = BAND_AXES[band];
        if (
            maxHoldBandRef.current !== band ||
            !maxHoldRef.current ||
            maxHoldRef.current.length !== rfSweep.values.length
        ) {
            maxHoldBandRef.current = band;
            maxHoldRef.current = new Float32Array(rfSweep.values);
        } else if (isCapturing || bandBeacons.length > 0) {
            const mh = maxHoldRef.current;
            for (let i = 0; i < mh.length; i++) {
                if (rfSweep.values[i] > mh[i]) {
                    mh[i] = rfSweep.values[i];
                }
            }
        }
        const span = cfg.maxCh - cfg.minCh;
        const mh = maxHoldRef.current;
        const pts: [number, number][] = new Array(mh.length);
        for (let i = 0; i < mh.length; i++) {
            const ch = Number((cfg.minCh + (i / (mh.length - 1)) * span).toFixed(2));
            pts[i] = [ch, Number(mh[i].toFixed(1))];
        }
        return pts;
    }, [band, rfSweep, isCapturing, bandBeacons.length, waterfallResetToken]);

    const handleResetHoldAndWaterfall = () => {
        maxHoldRef.current = null;
        setWaterfallResetToken((n) => n + 1);
    };

    // Build ECharts option:
    //  1. Realistic OFDM domes with `areaStyle.origin = 'start'` (fills UNDER the arch!)
    //  2. Live raw-packet RF trace + Max-Hold envelope
    //  3. Prominent clickable Peak Markers + collision-avoided SSID labels!
    const chartOption = useMemo<AetherChartOption>(() => {
        const cfg = BAND_AXES[band];
        const series: (LineSeriesOption | ScatterSeriesOption)[] = [];

        // Layer 1: Max-Hold RF Envelope (subtle amber peak-hold trace)
        if (showMaxHold && (isCapturing || bandBeacons.length > 0 || spectrumBins.length > 0)) {
            series.push({
                id: "__rf-maxhold__",
                name: "Max Hold",
                type: "line",
                smooth: 0.15,
                showSymbol: false,
                silent: true,
                z: 2,
                lineStyle: {
                    width: 1.25,
                    type: "dashed",
                    color: "rgba(245, 158, 11, 0.55)",
                },
                data: maxHoldPoints,
            });
        }

        // Layer 2: AP OFDM Channel Arches (shaded UNDER each arch via origin: 'start'!)
        if (showArches) {
            for (const ap of bandBeacons) {
                const color = colorForBssid(ap.bssid);
                const { centerCh, halfWidthCh } = getApGeometry(ap);
                const isSelected = selectedBssid === ap.bssid;
                const dimmed = selectedBssid !== null && !isSelected;
                const hiddenBySolo = soloMode && dimmed;

                const lineOpacity = hiddenBySolo ? 0.08 : dimmed ? 0.22 : isSelected ? 1.0 : 0.9;
                const topAlpha = hiddenBySolo ? 0.01 : dimmed ? 0.04 : isSelected ? 0.42 : 0.24;

                series.push({
                    id: ap.bssid,
                    name: ap.ssid || ap.bssid,
                    type: "line",
                    smooth: 0.2,
                    showSymbol: false,
                    z: isSelected ? 14 : 6,
                    cursor: "pointer",
                    emphasis: {
                        focus: "none",
                        lineStyle: { width: 3 },
                    },
                    lineStyle: {
                        width: isSelected ? 3 : 2,
                        color,
                        opacity: lineOpacity,
                    },
                    // CRITICAL: `origin: 'start'` anchors shading to yAxis.min (-100 dBm)
                    // so every arch fills cleanly UNDER the curve, never above it!
                    areaStyle: {
                        origin: "start",
                        color: {
                            type: "linear",
                            x: 0,
                            y: 0,
                            x2: 0,
                            y2: 1,
                            colorStops: [
                                { offset: 0, color },
                                { offset: 1, color: "rgba(9, 12, 18, 0.02)" },
                            ],
                        },
                        opacity: topAlpha,
                    },
                    markLine: isSelected
                        ? {
                              silent: true,
                              symbol: "none",
                              lineStyle: {
                                  color,
                                  width: 1.25,
                                  type: "dashed",
                                  opacity: 0.8,
                              },
                              label: {
                                  show: true,
                                  formatter: `CH ${ap.channel} · ${ap.frequency_mhz} MHz`,
                                  color,
                                  backgroundColor: "#10141B",
                                  borderColor: color,
                                  borderWidth: 1,
                                  borderRadius: 4,
                                  padding: [2, 6],
                                  fontFamily: "Fira Code, monospace",
                                  fontSize: 10,
                              },
                              data: [{ xAxis: centerCh }],
                          }
                        : undefined,
                    data: buildOfdmArch(centerCh, ap.rssi, halfWidthCh),
                });
            }
        }

        // Layer 3: Live Simulated RF Power Spectral Density Trace (from ALL raw 802.11 packets)
        if (showLiveTrace && (isCapturing || bandBeacons.length > 0 || spectrumBins.length > 0)) {
            series.push({
                id: "__rf-live__",
                name: "Live Raw RF",
                type: "line",
                smooth: 0.15,
                showSymbol: false,
                silent: true,
                z: 10,
                lineStyle: {
                    width: 1.5,
                    color: "rgba(232, 238, 247, 0.78)",
                },
                areaStyle: {
                    origin: "start",
                    color: {
                        type: "linear",
                        x: 0,
                        y: 0,
                        x2: 0,
                        y2: 1,
                        colorStops: [
                            { offset: 0, color: "rgba(24, 224, 192, 0.14)" },
                            { offset: 1, color: "rgba(24, 224, 192, 0.0)" },
                        ],
                    },
                },
                data: rfSweep.points,
            });
        }

        // Layer 4: Prominent Clickable Peak Dots + Collision-Avoided SSID Labels
        if (bandBeacons.length > 0) {
            // Track placed labels to gently stagger vertically when peaks crowd the same channel
            const placed: { ch: number; rssi: number; tier: number }[] = [];
            const chProximity = band === "2.4" ? 1.7 : 9;

            const peakData = bandBeacons.map((ap, idx) => {
                const color = colorForBssid(ap.bssid);
                const { centerCh } = getApGeometry(ap);
                const isSelected = selectedBssid === ap.bssid;
                const dimmed = selectedBssid !== null && !isSelected;

                // Determine non-overlapping vertical offset tier for SSID badge
                let tier = 0;
                for (const p of placed) {
                    if (Math.abs(p.ch - centerCh) < chProximity && Math.abs(p.rssi - ap.rssi) < 10) {
                        tier = Math.max(tier, p.tier + 1);
                    }
                }
                placed.push({ ch: centerCh, rssi: ap.rssi, tier });

                const rawName = ap.ssid || ap.bssid.slice(-8);
                const shortName = rawName.length > 15 ? `${rawName.slice(0, 14)}…` : rawName;
                // Show labels for selected AP + top 12 strongest APs to keep chart readable
                const displayLabel = isSelected || (showPeakLabels && idx < 12 && (!soloMode || isSelected));

                return {
                    name: ap.ssid || ap.bssid,
                    bssid: ap.bssid,
                    value: [centerCh, ap.rssi],
                    symbolSize: isSelected ? 14 : dimmed ? 7 : 10,
                    itemStyle: {
                        color: "#090B0F",
                        borderColor: color,
                        borderWidth: isSelected ? 3 : 2.25,
                        opacity: soloMode && dimmed ? 0.15 : dimmed ? 0.4 : 1,
                    },
                    label: {
                        show: displayLabel,
                        position: "top" as const,
                        distance: 11 + Math.min(tier, 3) * 18,
                        formatter: isSelected ? `${shortName} (${ap.rssi})` : shortName,
                        color: isSelected ? "#090B0F" : "#E8EEF7",
                        backgroundColor: isSelected ? color : "#0E131B",
                        borderColor: color,
                        borderWidth: 1,
                        borderRadius: 4,
                        padding: [2, 6],
                        fontFamily: "Fira Code, Hack, monospace",
                        fontSize: isSelected ? 11 : 10,
                        fontWeight: isSelected ? ("bold" as const) : ("normal" as const),
                    },
                };
            });

            series.push({
                id: "__ap-peaks__",
                name: "Access Point Peaks",
                type: "scatter",
                z: 30,
                cursor: "pointer",
                emphasis: {
                    scale: 1.35,
                },
                data: peakData,
            });
        }

        return {
            backgroundColor: "transparent",
            animation: false,
            grid: {
                left: 58,
                right: 20,
                top: 34,
                bottom: 34,
            },
            tooltip: {
                trigger: "item",
                backgroundColor: "#131821",
                borderColor: "#2E3B50",
                borderWidth: 1,
                textStyle: {
                    color: "#E8EEF7",
                    fontFamily: "Fira Code, Hack, monospace",
                    fontSize: 11,
                },
                formatter: (params: unknown) => {
                    const p = params as {
                        seriesId?: string;
                        data?: { bssid?: string };
                    };
                    const targetId = p.data?.bssid || p.seriesId;
                    const ap = bandBeacons.find((item) => item.bssid === targetId);
                    if (!ap) return "";
                    const { widthMhz } = getApGeometry(ap);
                    const title = ap.ssid || "&lt;hidden network&gt;";
                    return [
                        `<div style="font-weight:700;margin-bottom:3px;color:#E8EEF7;">${title}</div>`,
                        `<div style="color:#8B98AD;">${ap.bssid} · ${ap.security || "—"}</div>`,
                        `<div style="margin-top:3px;">CH ${ap.channel} (${widthMhz} MHz · ${ap.frequency_mhz} MHz) · <strong style="color:#18E0C0;">${ap.rssi} dBm</strong></div>`,
                        `<div style="color:#5B677C;font-size:10px;margin-top:3px;">Click peak to inspect &amp; audit</div>`,
                    ].join("");
                },
            },
            xAxis: {
                type: "value",
                min: cfg.minCh,
                max: cfg.maxCh,
                interval: cfg.tickInterval,
                axisLine: { lineStyle: { color: "#222B3A" } },
                axisTick: { lineStyle: { color: "#222B3A" } },
                axisLabel: {
                    color: "#8B98AD",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 10,
                    formatter: (val: number) => {
                        if (!Number.isInteger(val)) return "";
                        if (band === "2.4" && (val < 1 || val > 14)) return "";
                        return `CH ${val}`;
                    },
                },
                splitLine: {
                    show: true,
                    lineStyle: { color: "#1A2230", type: "dashed" },
                },
            },
            yAxis: {
                type: "value",
                min: SPECTRUM_FLOOR_DBM,
                max: SPECTRUM_CEIL_DBM,
                interval: 20,
                name: "dBm",
                nameLocation: "end",
                nameGap: 10,
                nameTextStyle: {
                    color: "#5B677C",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 10,
                    align: "right",
                },
                axisLine: { lineStyle: { color: "#222B3A" } },
                axisLabel: {
                    color: "#8B98AD",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 10,
                },
                splitLine: {
                    lineStyle: { color: "#1A2230", type: "dashed" },
                },
            },
            series,
        };
    }, [
        band,
        bandBeacons,
        selectedBssid,
        soloMode,
        showArches,
        showPeakLabels,
        showLiveTrace,
        showMaxHold,
        isCapturing,
        spectrumBins.length,
        rfSweep.points,
        maxHoldPoints,
    ]);

    const handleChartClick = (params: ChartClickPayload) => {
        const dataRecord = params.data as { bssid?: string } | undefined;
        const clickedBssid =
            dataRecord?.bssid ||
            (params.seriesId && !params.seriesId.startsWith("__") ? params.seriesId : undefined);

        if (clickedBssid) {
            setSelectedBssid(clickedBssid);
        }
    };

    // Allow clicking ANYWHERE inside an arch body or near a peak to select that AP effortlessly
    const handlePlotClick = ([clickCh, clickDbm]: [number, number]) => {
        if (bandBeacons.length === 0) return;

        // 1. Prefer APs whose OFDM dome encloses the clicked (ch, dBm) point, picking the tightest dome ceiling
        let enclosedBest: (typeof bandBeacons)[number] | null = null;
        let smallestMargin = Infinity;

        for (const ap of bandBeacons) {
            const { centerCh, halfWidthCh } = getApGeometry(ap);
            const u = (clickCh - centerCh) / halfWidthCh;
            if (Math.abs(u) > 1) continue;
            const curveDbm =
                SPECTRUM_FLOOR_DBM + (ap.rssi - SPECTRUM_FLOOR_DBM) * ofdmMaskGain(u);
            if (clickDbm <= curveDbm + 4) {
                const margin = Math.abs(curveDbm - clickDbm) + Math.abs(u) * 6;
                if (margin < smallestMargin) {
                    smallestMargin = margin;
                    enclosedBest = ap;
                }
            }
        }

        if (enclosedBest) {
            setSelectedBssid(enclosedBest.bssid);
            return;
        }

        // 2. Fallback: nearest peak within reasonable click radius
        const chScale = band === "2.4" ? 1.6 : 12;
        let nearest: (typeof bandBeacons)[number] | null = null;
        let bestDist = Infinity;
        for (const ap of bandBeacons) {
            const { centerCh } = getApGeometry(ap);
            const dx = (clickCh - centerCh) / chScale;
            const dy = (clickDbm - ap.rssi) / 14;
            const dist = Math.hypot(dx, dy);
            if (dist < 1.35 && dist < bestDist) {
                bestDist = dist;
                nearest = ap;
            }
        }
        if (nearest) {
            setSelectedBssid(nearest.bssid);
        }
    };

    const handleWaterfallChannelClick = (ch: number) => {
        // Select strongest AP closest to the clicked waterfall channel
        let best: (typeof bandBeacons)[number] | null = null;
        let bestDist = Infinity;
        for (const ap of bandBeacons) {
            const { centerCh, halfWidthCh } = getApGeometry(ap);
            const dist = Math.abs(centerCh - ch);
            if (dist <= halfWidthCh + 1 && (dist < bestDist || (dist === bestDist && (!best || ap.rssi > best.rssi)))) {
                best = ap;
                bestDist = dist;
            }
        }
        if (best) {
            setSelectedBssid(best.bssid);
        }
    };

    const highlightWaterfall = useMemo(() => {
        if (!selectedAp) return null;
        const { centerCh, halfWidthCh } = getApGeometry(selectedAp);
        return {
            centerCh,
            halfWidthCh,
            color: colorForBssid(selectedAp.bssid),
        };
    }, [selectedAp]);

    const hasSpectrumData = bandBeacons.length > 0 || spectrumBins.some((b) => bandOf(b.frequency_mhz) === band);

    return (
        <div className="h-full min-h-0 flex flex-col gap-3.5">
            {/* Header + Signal Deck Bar */}
            <div className="flex flex-wrap items-center justify-between gap-3 shrink-0">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground">
                        RF Spectrum &amp; Waterfall
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        Click any peak to inspect security, bandwidth, clients &amp; audit · live RF trace synthesized from raw 802.11 frames
                    </p>
                </div>
                <DeckShare beacons={beacons} active={isCapturing} />
            </div>

            {/* Main Split Workspace */}
            <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-12 gap-4">
                {/* LEFT: Calibrated Spectrum + Aligned Waterfall Stack */}
                <div className="panel lg:col-span-8 2xl:col-span-9 min-h-0 flex flex-col overflow-hidden">
                    {/* Analyzer Toolbar */}
                    <div className="px-3.5 py-2.5 border-b border-border flex flex-wrap items-center justify-between gap-2.5 bg-surface-1 shrink-0">
                        {/* Band Switcher */}
                        <div className="flex items-center gap-1 bg-surface-0 p-1 rounded-md border border-border">
                            {(["2.4", "5", "6"] as const).map((b) => (
                                <button
                                    key={b}
                                    type="button"
                                    onClick={() => {
                                        setBand(b);
                                        setSelectedBssid(null);
                                        setSoloMode(false);
                                    }}
                                    className={cn(
                                        "px-2.5 py-1 rounded text-xs font-mono transition-colors cursor-pointer flex items-center gap-1.5",
                                        band === b
                                            ? "bg-surface-2 text-primary font-semibold border border-border-strong"
                                            : "text-muted-foreground hover:text-foreground border border-transparent"
                                    )}
                                >
                                    <span>{b} GHz</span>
                                    <span className="text-[10px] text-dim num-tabular">
                                        {bandCounts[b]}
                                    </span>
                                </button>
                            ))}
                        </div>

                        {/* Layer Toggles */}
                        <div className="flex flex-wrap items-center gap-1.5">
                            <button
                                type="button"
                                onClick={() => setShowArches((v) => !v)}
                                className={cn(
                                    "h-7 px-2 rounded font-mono text-[11px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                                    showArches
                                        ? "bg-surface-2 border-border-strong text-foreground"
                                        : "bg-surface-0 border-border text-dim hover:text-muted-foreground"
                                )}
                            >
                                <Layers className="w-3 h-3 text-primary" />
                                Arches
                            </button>
                            <button
                                type="button"
                                onClick={() => setShowPeakLabels((v) => !v)}
                                className={cn(
                                    "h-7 px-2 rounded font-mono text-[11px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                                    showPeakLabels
                                        ? "bg-surface-2 border-border-strong text-foreground"
                                        : "bg-surface-0 border-border text-dim hover:text-muted-foreground"
                                )}
                            >
                                <Tag className="w-3 h-3 text-band-5" />
                                Names
                            </button>
                            <button
                                type="button"
                                onClick={() => setShowLiveTrace((v) => !v)}
                                className={cn(
                                    "h-7 px-2 rounded font-mono text-[11px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                                    showLiveTrace
                                        ? "bg-surface-2 border-border-strong text-foreground"
                                        : "bg-surface-0 border-border text-dim hover:text-muted-foreground"
                                )}
                            >
                                <Activity className="w-3 h-3 text-foreground" />
                                Raw RF
                            </button>
                            <button
                                type="button"
                                onClick={() => setShowMaxHold((v) => !v)}
                                className={cn(
                                    "h-7 px-2 rounded font-mono text-[11px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                                    showMaxHold
                                        ? "bg-signal-warn/12 border-signal-warn/40 text-signal-warn"
                                        : "bg-surface-0 border-border text-dim hover:text-muted-foreground"
                                )}
                            >
                                <TrendingUp className="w-3 h-3" />
                                Max Hold
                            </button>
                            <button
                                type="button"
                                onClick={() => setShowWaterfall((v) => !v)}
                                className={cn(
                                    "h-7 px-2 rounded font-mono text-[11px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                                    showWaterfall
                                        ? "bg-primary/12 border-primary/40 text-primary"
                                        : "bg-surface-0 border-border text-dim hover:text-muted-foreground"
                                )}
                            >
                                <Waves className="w-3 h-3" />
                                Waterfall
                            </button>
                            <button
                                type="button"
                                onClick={handleResetHoldAndWaterfall}
                                title="Clear Max-Hold trace and Waterfall history"
                                className="h-7 px-2 rounded bg-surface-0 hover:bg-surface-2 border border-border text-muted-foreground hover:text-foreground transition-colors inline-flex items-center gap-1 font-mono text-[11px] cursor-pointer"
                            >
                                <RotateCcw className="w-3 h-3" />
                            </button>
                        </div>
                    </div>

                    {/* Upper Chart: RF Spectrum Power & Clickable Peaks */}
                    <div
                        className={cn(
                            "rf-grid-bg relative min-h-[220px]",
                            showWaterfall ? "flex-[1.35]" : "flex-1"
                        )}
                    >
                        {!hasSpectrumData && !isCapturing ? (
                            <div className="absolute inset-0 flex flex-col items-center justify-center text-center p-6 pointer-events-none">
                                <Radio className="w-8 h-8 text-dim mb-2.5" />
                                <p className="font-display text-sm font-semibold text-foreground">
                                    No {band} GHz RF activity yet
                                </p>
                                <p className="text-xs text-muted-foreground mt-1 max-w-sm">
                                    Start a live capture from the top bar to plot OFDM channel arches, clickable peak markers, live raw-packet RF energy, and the scrolling waterfall.
                                </p>
                            </div>
                        ) : (
                            <EChart
                                option={chartOption}
                                replaceMerge="series"
                                onSeriesClick={handleChartClick}
                                onPlotClick={handlePlotClick}
                                className="w-full h-full"
                            />
                        )}
                    </div>

                    {/* Lower Pane: Pixel-Aligned Scrolling RF Waterfall Spectrogram */}
                    {showWaterfall && (
                        <div className="flex-[0.9] min-h-[145px] border-t border-border flex flex-col bg-[#090C12]">
                            {/* Waterfall Header + Color Scale Legend */}
                            <div className="px-3.5 py-1.5 bg-surface-1 border-b border-border/80 flex flex-wrap items-center justify-between gap-2 shrink-0">
                                <div className="flex items-center gap-2 font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                                    <Waves className="w-3 h-3 text-primary" />
                                    <span>Waterfall Spectrogram</span>
                                    <span className="text-dim">·</span>
                                    <span className="text-dim normal-case">
                                        {channelToFreqApprox(BAND_AXES[band].minCh + 1, band)}–
                                        {channelToFreqApprox(BAND_AXES[band].maxCh - 1, band)} MHz
                                    </span>
                                </div>

                                {/* Calibrated Thermal dBm Color Ramp Legend */}
                                <div className="flex items-center gap-2 font-mono text-[10px] text-dim num-tabular">
                                    <span>-100</span>
                                    <div
                                        className="w-28 h-2 rounded-sm border border-border/70"
                                        style={{
                                            background:
                                                "linear-gradient(90deg, #090C12 0%, #0D5672 30%, #18E0C0 50%, #34D399 66%, #F59E0B 80%, #F43F5E 92%, #FFF1F2 100%)",
                                        }}
                                    />
                                    <span>-20 dBm</span>
                                </div>
                            </div>

                            <div className="flex-1 min-h-[100px]">
                                <WaterfallCanvas
                                    band={band}
                                    sweepValues={rfSweep.values}
                                    sweepId={spectrumSweepId}
                                    isLive={isCapturing}
                                    highlightChannel={highlightWaterfall}
                                    onChannelClick={handleWaterfallChannelClick}
                                    resetToken={waterfallResetToken}
                                />
                            </div>
                        </div>
                    )}

                    {/* Bottom Raw Packet Telemetry Footer */}
                    <div className="px-4 py-2 border-t border-border bg-surface-1 flex flex-wrap items-center justify-between gap-3 font-mono text-[11px] num-tabular shrink-0">
                        <div className="flex flex-wrap items-center gap-3 text-muted-foreground">
                            <span>
                                Raw RF:{" "}
                                <strong className="text-foreground">{rawPacketsPerSec}</strong> pkt/s
                            </span>
                            <span className="text-dim">·</span>
                            <span className="text-[10px]">
                                Mgmt <span className="text-primary">{frameBreakdown.mgmt}</span> · Data{" "}
                                <span className="text-signal-good">{frameBreakdown.data}</span> · Ctrl{" "}
                                <span className="text-signal-warn">{frameBreakdown.ctrl}</span>
                            </span>
                            <span className="text-dim hidden sm:inline">·</span>
                            <span className="hidden sm:inline">
                                Traffic <strong className="text-foreground">{formatRateBytes(rawBytesPerSec)}</strong>
                            </span>
                        </div>
                        <div className="text-[10px] text-dim">
                            Noise Floor ~{rfSweep.noiseFloorDbm} dBm
                        </div>
                    </div>
                </div>

                {/* RIGHT: Click-to-Inspect AP Inspector OR Band Peak List */}
                <div className="panel lg:col-span-4 2xl:col-span-3 min-h-0 flex flex-col overflow-hidden">
                    {selectedAp ? (
                        <ApInspectorPanel
                            ap={selectedAp}
                            bandBeacons={bandBeacons}
                            rssiHistory={apRssiHistory.get(selectedAp.bssid) ?? []}
                            noiseFloorDbm={rfSweep.noiseFloorDbm}
                            selectedInterface={selectedInterface}
                            channelLock={channelLock}
                            soloMode={soloMode}
                            onToggleSolo={() => setSoloMode((v) => !v)}
                            onLockChannel={setChannelLock}
                            onSelectOtherAp={(bssid) => setSelectedBssid(bssid)}
                            onBack={() => {
                                setSelectedBssid(null);
                                setSoloMode(false);
                            }}
                        />
                    ) : (
                        <>
                            <div className="px-3.5 py-2.5 border-b border-border space-y-2 bg-surface-1 shrink-0">
                                <div className="flex items-center justify-between">
                                    <span className="font-mono text-xs uppercase tracking-wider text-muted-foreground">
                                        {band} GHz Peaks
                                    </span>
                                    <span className="font-mono text-[11px] text-dim num-tabular">
                                        {bandBeacons.length} AP{bandBeacons.length === 1 ? "" : "s"}
                                    </span>
                                </div>
                                {bandBeacons.length > 0 && (
                                    <div className="relative">
                                        <Search className="w-3.5 h-3.5 text-dim absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                                        <input
                                            type="text"
                                            value={listFilter}
                                            onChange={(e) => setListFilter(e.target.value)}
                                            placeholder="Filter peak name or CH…"
                                            className="instrument-input w-full h-7 pl-7 pr-2.5 text-[11px] font-mono placeholder:text-dim"
                                        />
                                    </div>
                                )}
                            </div>

                            <div className="flex-1 min-h-0 overflow-y-auto divide-y divide-border/50">
                                {filteredSidebarBeacons.length === 0 ? (
                                    <div className="p-6 text-center space-y-1">
                                        <p className="text-xs font-medium text-foreground">
                                            {bandBeacons.length > 0
                                                ? "No matching peaks"
                                                : `No ${band} GHz peaks yet`}
                                        </p>
                                        <p className="text-[11px] text-muted-foreground">
                                            Click any peak dot or arch on the spectrum graph to inspect its details, clients, and audit controls.
                                        </p>
                                    </div>
                                ) : (
                                    filteredSidebarBeacons.map((ap) => {
                                        const color = colorForBssid(ap.bssid);
                                        const q = getSignalQuality(ap.rssi);
                                        const { widthMhz } = getApGeometry(ap);

                                        return (
                                            <button
                                                key={ap.bssid}
                                                type="button"
                                                onClick={() => setSelectedBssid(ap.bssid)}
                                                className="w-full text-left px-3.5 py-2.5 hover:bg-surface-2/80 transition-colors cursor-pointer flex items-center gap-2.5 group"
                                            >
                                                <span
                                                    className="w-2.5 h-2.5 rounded-full shrink-0"
                                                    style={{ backgroundColor: color }}
                                                />
                                                <div className="min-w-0 flex-1">
                                                    <div className="flex items-center gap-1.5">
                                                        <span className="text-xs font-medium text-foreground truncate group-hover:text-primary transition-colors">
                                                            {ap.ssid || (
                                                                <span className="italic text-dim">
                                                                    &lt;hidden&gt;
                                                                </span>
                                                            )}
                                                        </span>
                                                        <SecurityBadge security={ap.security} />
                                                    </div>
                                                    <div className="font-mono text-[10px] text-muted-foreground num-tabular mt-0.5 flex items-center gap-2">
                                                        <span>
                                                            CH {ap.channel} · {widthMhz}M
                                                        </span>
                                                        {(ap.client_count ?? 0) > 0 && (
                                                            <span className="text-primary">
                                                                {ap.client_count} STA
                                                            </span>
                                                        )}
                                                    </div>
                                                </div>
                                                <span
                                                    className={cn(
                                                        "font-mono text-xs font-semibold num-tabular shrink-0",
                                                        q.textClass
                                                    )}
                                                >
                                                    {ap.rssi}
                                                </span>
                                            </button>
                                        );
                                    })
                                )}
                            </div>
                        </>
                    )}
                </div>
            </div>
        </div>
    );
}
