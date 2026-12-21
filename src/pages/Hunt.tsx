import { useEffect, useMemo, useState } from "react";
import { useSearchParams } from "react-router-dom";
import {
    Crosshair,
    Lock,
    Shuffle,
    TrendingUp,
    TrendingDown,
    Minus,
    Radio,
    Play,
    Square,
} from "lucide-react";
import { useBeaconCapture } from "../hooks/useBeaconCapture";
import { EChart, type AetherChartOption } from "../components/ui/EChart";
import { BandPill, SignalBars, getSignalQuality } from "../components/ui/SignalMeter";
import { cn } from "../components/ui/tooltip";

const COMMON_CHANNELS = [1, 6, 11, 36, 40, 44, 48, 149, 153, 157, 161];

export function Hunt() {
    const [searchParams] = useSearchParams();
    const {
        beacons,
        beaconStream,
        isCapturing,
        isTransitioning,
        selectedInterface,
        channelLock,
        setChannelLock,
        startCapture,
        stopCapture,
    } = useBeaconCapture();

    const [targetMac, setTargetMac] = useState(() =>
        (searchParams.get("bssid") || "").toUpperCase()
    );
    const [now, setNow] = useState(() => Date.now());

    // Sync query params if user clicked "Hunt" from Dashboard/Spectrum
    useEffect(() => {
        const paramBssid = searchParams.get("bssid");
        const paramCh = Number(searchParams.get("ch"));
        if (paramBssid) {
            setTargetMac(paramBssid.toUpperCase());
        }
        if (paramCh > 0) {
            void setChannelLock(paramCh);
        }
    }, [searchParams, setChannelLock]);

    // Smooth 1s rolling time-axis tick while hunting
    useEffect(() => {
        if (!targetMac.trim()) return;
        const id = window.setInterval(() => setNow(Date.now()), 1000);
        return () => window.clearInterval(id);
    }, [targetMac]);

    const cleanMac = targetMac.trim().toLowerCase();

    const discoveredList = useMemo(
        () => Array.from(beacons.values()).sort((a, b) => b.rssi - a.rssi),
        [beacons]
    );

    const targetMeta = useMemo(
        () => discoveredList.find((b) => b.bssid.toLowerCase() === cleanMac) ?? null,
        [discoveredList, cleanMac]
    );

    const windowStart = now - 60_000;

    const targetWindowData = useMemo(() => {
        if (!cleanMac) return [];
        return beaconStream.filter(
            (b) => b.bssid.toLowerCase() === cleanMac && b.timestamp_ms >= windowStart
        );
    }, [beaconStream, cleanMac, windowStart]);

    const metrics = useMemo(() => {
        if (targetWindowData.length === 0) {
            return {
                latest: targetMeta?.rssi ?? null,
                peak: targetMeta?.rssi ?? null,
                min: targetMeta?.rssi ?? null,
                avg: targetMeta?.rssi ?? null,
                trend: 0,
                samples: 0,
            };
        }

        let peak = -127;
        let min = 0;
        let sum = 0;
        for (const item of targetWindowData) {
            if (item.rssi > peak) peak = item.rssi;
            if (item.rssi < min) min = item.rssi;
            sum += item.rssi;
        }
        const latest = targetWindowData[targetWindowData.length - 1].rssi;
        const avg = Math.round(sum / targetWindowData.length);

        // Compare recent 6s average vs prior 6..18s average for approach/recede guidance
        const recent = targetWindowData.filter((b) => b.timestamp_ms >= now - 6000);
        const prior = targetWindowData.filter(
            (b) => b.timestamp_ms < now - 6000 && b.timestamp_ms >= now - 18000
        );
        let trend = 0;
        if (recent.length > 0 && prior.length > 0) {
            const recentAvg = recent.reduce((s, x) => s + x.rssi, 0) / recent.length;
            const priorAvg = prior.reduce((s, x) => s + x.rssi, 0) / prior.length;
            trend = Math.round(recentAvg - priorAvg);
        }

        return {
            latest,
            peak,
            min,
            avg,
            trend,
            samples: targetWindowData.length,
        };
    }, [targetWindowData, targetMeta, now]);

    const quality = metrics.latest !== null ? getSignalQuality(metrics.latest) : null;

    const chartOption = useMemo<AetherChartOption>(() => {
        const seriesData = targetWindowData.map((b) => [b.timestamp_ms, b.rssi]);
        const traceColor =
            metrics.latest !== null && metrics.latest >= -58
                ? "#22C55E"
                : metrics.latest !== null && metrics.latest >= -75
                    ? "#18E0C0"
                    : "#F43F5E";

        return {
            backgroundColor: "transparent",
            animation: false,
            grid: {
                left: 56,
                right: 22,
                top: 20,
                bottom: 36,
            },
            tooltip: {
                trigger: "axis",
                backgroundColor: "#131821",
                borderColor: "#2E3B50",
                borderWidth: 1,
                textStyle: {
                    color: "#E8EEF7",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 11,
                },
            },
            xAxis: {
                type: "time",
                min: windowStart,
                max: now,
                splitLine: { show: false },
                axisLine: { lineStyle: { color: "#222B3A" } },
                axisLabel: {
                    color: "#8B98AD",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 11,
                    formatter: "{mm}:{ss}",
                },
            },
            yAxis: {
                type: "value",
                min: -100,
                max: -20,
                interval: 20,
                name: "RSSI (dBm)",
                nameLocation: "middle",
                nameGap: 40,
                nameTextStyle: {
                    color: "#8B98AD",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 11,
                },
                axisLine: { lineStyle: { color: "#222B3A" } },
                axisLabel: {
                    color: "#8B98AD",
                    fontFamily: "Fira Code, monospace",
                    fontSize: 11,
                },
                splitLine: {
                    lineStyle: { color: "#1A2230", type: "dashed" },
                },
            },
            series: [
                {
                    name: "Target RSSI",
                    type: "line",
                    smooth: 0.2,
                    showSymbol: seriesData.length < 3,
                    symbolSize: 6,
                    lineStyle: { width: 2.5, color: traceColor },
                    itemStyle: { color: traceColor },
                    areaStyle: {
                        origin: "start",
                        color: {
                            type: "linear",
                            x: 0,
                            y: 0,
                            x2: 0,
                            y2: 1,
                            colorStops: [
                                { offset: 0, color: `${traceColor}40` },
                                { offset: 1, color: `${traceColor}00` },
                            ],
                        },
                    },
                    markLine: {
                        silent: true,
                        symbol: "none",
                        lineStyle: { type: "dotted", width: 1, opacity: 0.45 },
                        label: {
                            position: "insideEndTop",
                            fontFamily: "Fira Code, monospace",
                            fontSize: 10,
                        },
                        data: [
                            {
                                yAxis: -55,
                                lineStyle: { color: "#22C55E" },
                                label: { formatter: "Near (-55)", color: "#22C55E" },
                            },
                            {
                                yAxis: -80,
                                lineStyle: { color: "#F43F5E" },
                                label: { formatter: "Far (-80)", color: "#F43F5E" },
                            },
                        ],
                    },
                    data: seriesData,
                },
            ],
        };
    }, [targetWindowData, windowStart, now, metrics.latest]);

    const channelOptions = useMemo(() => {
        const set = new Set(COMMON_CHANNELS);
        if (targetMeta?.channel) set.add(targetMeta.channel);
        if (channelLock) set.add(channelLock);
        return Array.from(set).sort((a, b) => a - b);
    }, [targetMeta?.channel, channelLock]);

    return (
        <div className="h-full min-h-0 flex flex-col gap-4">
            {/* Header */}
            <div className="flex flex-wrap items-center justify-between gap-2 shrink-0">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground flex items-center gap-2.5">
                        <Crosshair className="w-5 h-5 text-danger" />
                        Hunt Mode
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        Real-time 60-second RSSI direction finder with direct channel locking
                    </p>
                </div>
            </div>

            {/* Content Grid */}
            <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-12 gap-4">
                {/* Left: Target & Channel Lock Controls */}
                <div className="panel lg:col-span-4 xl:col-span-3 p-4 flex flex-col gap-4 overflow-y-auto">
                    {/* Quick Target Picker */}
                    <div>
                        <label
                            htmlFor="hunt-target-select"
                            className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                        >
                            Discovered Target
                        </label>
                        <select
                            id="hunt-target-select"
                            value={targetMeta ? targetMeta.bssid : ""}
                            onChange={(e) => {
                                const bssid = e.target.value;
                                if (!bssid) return;
                                setTargetMac(bssid);
                                const found = discoveredList.find((ap) => ap.bssid === bssid);
                                if (found && found.channel > 0) {
                                    void setChannelLock(found.channel);
                                }
                            }}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono cursor-pointer"
                        >
                            <option value="" className="bg-surface-1">
                                {discoveredList.length > 0
                                    ? `Select from ${discoveredList.length} detected APs…`
                                    : "No APs discovered yet"}
                            </option>
                            {discoveredList.map((ap) => (
                                <option key={ap.bssid} value={ap.bssid} className="bg-surface-1">
                                    {ap.ssid || "<hidden>"} · CH{ap.channel} ({ap.rssi} dBm)
                                </option>
                            ))}
                        </select>
                    </div>

                    {/* Manual MAC Input */}
                    <div>
                        <label
                            htmlFor="hunt-mac-input"
                            className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                        >
                            Target BSSID (MAC)
                        </label>
                        <input
                            id="hunt-mac-input"
                            type="text"
                            placeholder="AA:BB:CC:DD:EE:FF"
                            value={targetMac}
                            onChange={(e) => setTargetMac(e.target.value.toUpperCase())}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono text-foreground placeholder:text-dim uppercase"
                        />
                    </div>

                    {/* Working Channel Lock Control */}
                    <div>
                        <div className="flex items-center justify-between mb-1.5">
                            <label
                                htmlFor="hunt-channel-lock"
                                className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground"
                            >
                                Radio Channel Lock
                            </label>
                            {targetMeta && targetMeta.channel > 0 && channelLock !== targetMeta.channel && (
                                <button
                                    type="button"
                                    onClick={() => void setChannelLock(targetMeta.channel)}
                                    className="text-[10px] font-mono text-primary hover:underline cursor-pointer"
                                >
                                    Lock CH {targetMeta.channel}
                                </button>
                            )}
                        </div>
                        <div className="flex items-center gap-2 min-w-0">
                            <select
                                id="hunt-channel-lock"
                                value={channelLock ?? 0}
                                onChange={(e) => {
                                    const val = Number(e.target.value);
                                    void setChannelLock(val > 0 ? val : null);
                                }}
                                className="instrument-input flex-1 min-w-0 h-9 px-2.5 text-xs font-mono cursor-pointer truncate"
                            >
                                <option value={0} className="bg-surface-1">
                                    Auto-Hop (All)
                                </option>
                                {channelOptions.map((ch) => (
                                    <option key={ch} value={ch} className="bg-surface-1">
                                        Lock CH {ch}
                                    </option>
                                ))}
                            </select>
                            {channelLock ? (
                                <button
                                    type="button"
                                    onClick={() => void setChannelLock(null)}
                                    title="Unlock to Auto-Hop"
                                    className="h-9 px-2.5 rounded-md bg-signal-warn/15 border border-signal-warn/40 text-signal-warn hover:bg-signal-warn/25 transition-colors cursor-pointer"
                                >
                                    <Lock className="w-3.5 h-3.5" />
                                </button>
                            ) : (
                                <div className="h-9 px-2.5 rounded-md bg-surface-0 border border-border text-dim flex items-center">
                                    <Shuffle className="w-3.5 h-3.5" />
                                </div>
                            )}
                        </div>
                        <p className="text-[11px] text-dim mt-1.5 leading-relaxed">
                            Locking to the target&apos;s channel increases beacon refresh rate for smoother tracking.
                        </p>
                    </div>

                    {/* Target Details Card */}
                    {targetMeta && (
                        <div className="p-3 rounded-md bg-surface-0 border border-border space-y-2 text-xs">
                            <div className="flex items-center justify-between gap-2">
                                <span className="font-medium text-foreground truncate">
                                    {targetMeta.ssid || "<hidden>"}
                                </span>
                                <BandPill frequencyMhz={targetMeta.frequency_mhz} />
                            </div>
                            <div className="grid grid-cols-2 gap-2 font-mono text-[11px] text-muted-foreground num-tabular">
                                <div>CH {targetMeta.channel}</div>
                                <div className="text-right">{targetMeta.frequency_mhz} MHz</div>
                                <div>60s Samples</div>
                                <div className="text-right text-foreground">{metrics.samples}</div>
                            </div>
                        </div>
                    )}

                    {/* Engage / Disengage Button */}
                    <button
                        type="button"
                        disabled={isTransitioning}
                        onClick={() => {
                            if (isCapturing) void stopCapture();
                            else void startCapture(selectedInterface);
                        }}
                        className={cn(
                            "mt-auto h-10 w-full rounded-md font-medium text-xs tracking-wide transition-colors flex items-center justify-center gap-2 cursor-pointer disabled:opacity-50",
                            isCapturing
                                ? "bg-danger/15 border border-danger/60 text-danger hover:bg-danger hover:text-danger-foreground"
                                : "bg-primary text-primary-foreground font-semibold hover:bg-primary-hover"
                        )}
                    >
                        {isCapturing ? (
                            <>
                                <Square className="w-3.5 h-3.5 fill-current" />
                                Disengage Tracker
                            </>
                        ) : (
                            <>
                                <Play className="w-3.5 h-3.5 fill-current" />
                                Engage on {selectedInterface}
                            </>
                        )}
                    </button>
                </div>

                {/* Right: Live RSSI Gauge + 60s Oscilloscope Trace */}
                <div className="panel lg:col-span-8 xl:col-span-9 min-h-[340px] flex flex-col overflow-hidden">
                    {/* Telemetry Readout Header */}
                    <div className="px-5 py-4 border-b border-border flex flex-wrap items-center justify-between gap-4 bg-surface-1">
                        <div className="flex items-center gap-4">
                            <div className="flex items-baseline gap-1.5">
                                <span
                                    className={cn(
                                        "font-mono text-4xl font-bold num-tabular leading-none",
                                        quality ? quality.textClass : "text-dim"
                                    )}
                                >
                                    {metrics.latest !== null ? metrics.latest : "--"}
                                </span>
                                <span className="font-mono text-xs text-muted-foreground">dBm</span>
                            </div>

                            {metrics.latest !== null && (
                                <div className="flex items-center gap-3">
                                    <SignalBars rssi={metrics.latest} />
                                    <span
                                        className={cn(
                                            "inline-flex items-center gap-1 px-2 py-0.5 rounded font-mono text-[11px] border",
                                            metrics.trend >= 2
                                                ? "bg-signal-good/12 border-signal-good/30 text-signal-good"
                                                : metrics.trend <= -2
                                                    ? "bg-danger/12 border-danger/30 text-danger"
                                                    : "bg-surface-2 border-border text-muted-foreground"
                                        )}
                                    >
                                        {metrics.trend >= 2 ? (
                                            <>
                                                <TrendingUp className="w-3 h-3" />
                                                Approaching (+{metrics.trend})
                                            </>
                                        ) : metrics.trend <= -2 ? (
                                            <>
                                                <TrendingDown className="w-3 h-3" />
                                                Receding ({metrics.trend})
                                            </>
                                        ) : (
                                            <>
                                                <Minus className="w-3 h-3" />
                                                Steady
                                            </>
                                        )}
                                    </span>
                                </div>
                            )}
                        </div>

                        {/* Min / Avg / Peak Stats */}
                        <div className="flex items-center gap-5 font-mono text-xs num-tabular">
                            <div>
                                <div className="text-[10px] uppercase text-dim">Peak</div>
                                <div className="text-signal-good font-semibold">
                                    {metrics.peak !== null ? `${metrics.peak} dBm` : "--"}
                                </div>
                            </div>
                            <div className="h-6 w-px bg-border" />
                            <div>
                                <div className="text-[10px] uppercase text-dim">Avg</div>
                                <div className="text-foreground font-semibold">
                                    {metrics.avg !== null ? `${metrics.avg} dBm` : "--"}
                                </div>
                            </div>
                            <div className="h-6 w-px bg-border" />
                            <div>
                                <div className="text-[10px] uppercase text-dim">Min</div>
                                <div className="text-muted-foreground font-semibold">
                                    {metrics.min !== null ? `${metrics.min} dBm` : "--"}
                                </div>
                            </div>
                        </div>
                    </div>

                    {/* Proximity Bar */}
                    <div className="h-1.5 w-full bg-surface-0">
                        <div
                            className={cn(
                                "h-full transition-all duration-300",
                                quality ? quality.barClass : "bg-transparent"
                            )}
                            style={{ width: `${quality ? quality.percent : 0}%` }}
                        />
                    </div>

                    {/* Oscilloscope Graph */}
                    <div className="flex-1 min-h-[260px] rf-grid-bg relative">
                        {!cleanMac ? (
                            <div className="absolute inset-0 flex flex-col items-center justify-center p-6 text-center pointer-events-none">
                                <div className="w-20 h-20 rounded-full border border-border-strong flex items-center justify-center relative mb-4">
                                    <div className="w-10 h-10 rounded-full border border-danger/35 flex items-center justify-center">
                                        <Crosshair className="w-4 h-4 text-danger/80" />
                                    </div>
                                </div>
                                <h3 className="font-display text-sm font-semibold text-foreground">
                                    Select a Target BSSID
                                </h3>
                                <p className="text-xs text-muted-foreground mt-1 max-w-xs">
                                    Choose a discovered access point from the left panel or click &ldquo;Hunt&rdquo; on any network in Overview.
                                </p>
                            </div>
                        ) : targetWindowData.length === 0 ? (
                            <div className="absolute inset-0 flex flex-col items-center justify-center p-6 text-center pointer-events-none">
                                <Radio
                                    className={cn(
                                        "w-7 h-7 mb-2.5",
                                        isCapturing ? "text-danger live-dot" : "text-dim"
                                    )}
                                />
                                <h3 className="font-display text-sm font-semibold text-foreground">
                                    Waiting for frames from{" "}
                                    <span className="font-mono text-primary">{targetMac}</span>
                                </h3>
                                <p className="text-xs text-muted-foreground mt-1 max-w-xs">
                                    {isCapturing
                                        ? channelLock
                                            ? `Listening on locked Channel ${channelLock}…`
                                            : "Scanning channels. Lock to the AP's channel for faster updates."
                                        : "Click Engage to begin live RSSI tracking."}
                                </p>
                            </div>
                        ) : (
                            <EChart option={chartOption} className="w-full h-full" />
                        )}
                    </div>
                </div>
            </div>
        </div>
    );
}
