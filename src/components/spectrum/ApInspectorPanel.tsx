import { useMemo, useState } from "react";
import { useNavigate } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import {
    ArrowLeft,
    Copy,
    Check,
    Crosshair,
    ShieldAlert,
    Lock,
    Unlock,
    Eye,
    EyeOff,
    Send,
    Users,
    Radio,
    Layers,
    Loader2,
    CheckCircle2,
    AlertTriangle,
} from "lucide-react";
import {
    formatTauriError,
    isTauriRuntime,
    type BeaconFrame,
    type DeauthResult,
} from "../../types/capture";
import { lookupVendor } from "../../utils/oui";
import {
    SPECTRUM_CEIL_DBM,
    SPECTRUM_FLOOR_DBM,
    colorForBssid,
    findOverlappingAps,
    getApGeometry,
} from "../../utils/rfSpectrum";
import { BandPill, SignalBars, getSignalQuality } from "../ui/SignalMeter";
import { cn } from "../ui/tooltip";

export interface ApInspectorPanelProps {
    ap: BeaconFrame;
    bandBeacons: BeaconFrame[];
    rssiHistory: number[];
    noiseFloorDbm: number;
    selectedInterface: string;
    channelLock: number | null;
    soloMode: boolean;
    onToggleSolo: () => void;
    onLockChannel: (ch: number | null) => Promise<void>;
    onSelectOtherAp: (bssid: string) => void;
    onBack: () => void;
}

export function SecurityBadge({ security }: { security?: string }) {
    const label = security || "Unknown";
    let cls = "bg-surface-2 text-muted-foreground border-border";
    if (label === "Open" || label === "WEP") {
        cls = "bg-danger/15 text-danger border-danger/35";
    } else if (label === "WPA") {
        cls = "bg-signal-warn/15 text-signal-warn border-signal-warn/35";
    } else if (label.includes("WPA3")) {
        cls = "bg-signal-good/15 text-signal-good border-signal-good/35";
    } else if (label.includes("WPA2")) {
        cls = "bg-band-5/15 text-band-5 border-band-5/35";
    }
    return (
        <span
            className={cn(
                "inline-flex items-center px-1.5 py-0.5 rounded font-mono text-[10px] font-medium border",
                cls
            )}
        >
            {label}
        </span>
    );
}

function MiniRssiSparkline({ points, color }: { points: number[]; color: string }) {
    const w = 220;
    const h = 44;
    if (points.length < 2) {
        return (
            <div className="h-[44px] flex items-center justify-center font-mono text-[10px] text-dim bg-surface-0 rounded border border-border/60">
                Collecting signal history…
            </div>
        );
    }

    const span = SPECTRUM_CEIL_DBM - SPECTRUM_FLOOR_DBM;
    const coords = points.map((val, i) => {
        const x = (i / (points.length - 1)) * w;
        const clamped = Math.max(SPECTRUM_FLOOR_DBM, Math.min(SPECTRUM_CEIL_DBM, val));
        const y = h - 4 - ((clamped - SPECTRUM_FLOOR_DBM) / span) * (h - 8);
        return { x: Number(x.toFixed(1)), y: Number(y.toFixed(1)) };
    });

    const linePath = coords.map((c, i) => `${i === 0 ? "M" : "L"}${c.x},${c.y}`).join(" ");
    const areaPath = `${linePath} L${w},${h} L0,${h} Z`;
    const last = coords[coords.length - 1];

    return (
        <div className="rounded bg-surface-0 border border-border/60 overflow-hidden">
            <svg viewBox={`0 0 ${w} ${h}`} className="w-full h-[44px] block" preserveAspectRatio="none">
                <defs>
                    <linearGradient id="ap-spark-grad" x1="0" y1="0" x2="0" y2="1">
                        <stop offset="0%" stopColor={color} stopOpacity="0.32" />
                        <stop offset="100%" stopColor={color} stopOpacity="0.0" />
                    </linearGradient>
                </defs>
                <path d={areaPath} fill="url(#ap-spark-grad)" />
                <path d={linePath} fill="none" stroke={color} strokeWidth="1.75" />
                <circle cx={last.x} cy={last.y} r="2.5" fill={color} />
            </svg>
        </div>
    );
}

function formatTrafficBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

export function ApInspectorPanel({
    ap,
    bandBeacons,
    rssiHistory,
    noiseFloorDbm,
    selectedInterface,
    channelLock,
    soloMode,
    onToggleSolo,
    onLockChannel,
    onSelectOtherAp,
    onBack,
}: ApInspectorPanelProps) {
    const navigate = useNavigate();
    const [copiedMac, setCopiedMac] = useState<string | null>(null);
    const [deauthArmed, setDeauthArmed] = useState(false);
    const [deauthBusy, setDeauthBusy] = useState(false);
    const [deauthStatus, setDeauthStatus] = useState<{ ok: boolean; text: string } | null>(null);

    const traceColor = colorForBssid(ap.bssid);
    const vendor = lookupVendor(ap.bssid);
    const quality = getSignalQuality(ap.rssi);
    const geom = getApGeometry(ap);
    const effectiveNoise = ap.noise_dbm ?? noiseFloorDbm;
    const snr = Math.max(0, ap.rssi - effectiveNoise);
    const isLockedToThis = channelLock === ap.channel;

    const historyStats = useMemo(() => {
        const list = rssiHistory.length > 0 ? rssiHistory : [ap.rssi];
        let peak = -127;
        let min = 0;
        for (const v of list) {
            if (v > peak) peak = v;
            if (v < min) min = v;
        }
        return { peak, min };
    }, [rssiHistory, ap.rssi]);

    const overlap = useMemo(() => findOverlappingAps(ap, bandBeacons), [ap, bandBeacons]);

    const copyMac = (mac: string) => {
        navigator.clipboard.writeText(mac).then(() => {
            setCopiedMac(mac);
            window.setTimeout(() => setCopiedMac((c) => (c === mac ? null : c)), 1500);
        });
    };

    const handleQuickDeauth = async () => {
        if (!deauthArmed) {
            setDeauthArmed(true);
            setDeauthStatus(null);
            window.setTimeout(() => setDeauthArmed(false), 4000);
            return;
        }
        setDeauthArmed(false);
        if (!isTauriRuntime()) {
            setDeauthStatus({ ok: false, text: "Native Tauri backend required." });
            return;
        }
        setDeauthBusy(true);
        setDeauthStatus(null);
        try {
            const res = await invoke<DeauthResult>("send_deauth", {
                interfaceName: selectedInterface,
                bssid: ap.bssid,
                count: 3,
                channel: ap.channel > 0 ? ap.channel : null,
            });
            setDeauthStatus({ ok: res.success, text: res.message });
        } catch (err: unknown) {
            setDeauthStatus({ ok: false, text: formatTauriError(err) });
        } finally {
            setDeauthBusy(false);
        }
    };

    return (
        <div className="flex flex-col h-full min-h-0">
            {/* Top Back Bar */}
            <div className="px-3.5 py-2.5 border-b border-border flex items-center justify-between gap-2 bg-surface-1 shrink-0">
                <button
                    type="button"
                    onClick={onBack}
                    className="inline-flex items-center gap-1.5 font-mono text-[11px] text-muted-foreground hover:text-foreground transition-colors cursor-pointer"
                >
                    <ArrowLeft className="w-3.5 h-3.5" />
                    All Peaks
                </button>
                <button
                    type="button"
                    onClick={onToggleSolo}
                    title="Dim all other AP arches on the spectrum to isolate this channel"
                    className={cn(
                        "px-2 py-0.5 rounded font-mono text-[10px] border inline-flex items-center gap-1 transition-colors cursor-pointer",
                        soloMode
                            ? "bg-primary/15 border-primary/50 text-primary"
                            : "bg-surface-2 border-border text-muted-foreground hover:text-foreground"
                    )}
                >
                    {soloMode ? <Eye className="w-3 h-3" /> : <EyeOff className="w-3 h-3" />}
                    {soloMode ? "Solo On" : "Solo"}
                </button>
            </div>

            {/* Scrollable Inspector Body */}
            <div className="flex-1 min-h-0 overflow-y-auto p-4 space-y-4">
                {/* Identity Block */}
                <div className="space-y-2">
                    <div className="flex items-start gap-2.5">
                        <span
                            className="w-3 h-3 rounded-full mt-1 shrink-0 ring-2 ring-surface-0"
                            style={{ backgroundColor: traceColor }}
                        />
                        <div className="min-w-0 flex-1">
                            <h3 className="font-display text-base font-bold text-foreground truncate leading-tight">
                                {ap.ssid || (
                                    <span className="italic text-dim font-normal">&lt;Hidden SSID&gt;</span>
                                )}
                            </h3>
                            <div className="flex items-center gap-1.5 mt-1">
                                <span className="font-mono text-xs text-muted-foreground num-tabular">
                                    {ap.bssid}
                                </span>
                                <button
                                    type="button"
                                    onClick={() => copyMac(ap.bssid)}
                                    title="Copy BSSID"
                                    className="p-0.5 rounded text-dim hover:text-foreground cursor-pointer"
                                >
                                    {copiedMac === ap.bssid ? (
                                        <Check className="w-3 h-3 text-signal-good" />
                                    ) : (
                                        <Copy className="w-3 h-3" />
                                    )}
                                </button>
                            </div>
                            <div className="text-[11px] text-dim mt-0.5">{vendor}</div>
                        </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                        <BandPill frequencyMhz={ap.frequency_mhz} />
                        <SecurityBadge security={ap.security} />
                        {ap.wifi_standard && (
                            <span className="px-1.5 py-0.5 rounded font-mono text-[10px] bg-surface-2 border border-border text-foreground">
                                {ap.wifi_standard}
                            </span>
                        )}
                        <span className="px-1.5 py-0.5 rounded font-mono text-[10px] bg-surface-0 border border-border text-primary">
                            {geom.widthMhz} MHz
                        </span>
                    </div>
                </div>

                {/* Live Signal + Sparkline */}
                <div className="p-3 rounded-lg bg-surface-0/80 border border-border space-y-2.5">
                    <div className="flex items-center justify-between">
                        <div className="flex items-baseline gap-1.5">
                            <span
                                className={cn(
                                    "font-mono text-2xl font-bold num-tabular leading-none",
                                    quality.textClass
                                )}
                            >
                                {ap.rssi}
                            </span>
                            <span className="font-mono text-[11px] text-muted-foreground">dBm</span>
                        </div>
                        <div className="flex items-center gap-2">
                            <SignalBars rssi={ap.rssi} />
                            <span className="font-mono text-[11px] text-muted-foreground num-tabular">
                                SNR +{snr} dB
                            </span>
                        </div>
                    </div>

                    <MiniRssiSparkline points={rssiHistory} color={traceColor} />

                    <div className="flex items-center justify-between font-mono text-[10px] text-muted-foreground num-tabular">
                        <span>Peak {historyStats.peak} dBm</span>
                        <span>Noise ~{effectiveNoise} dBm</span>
                        <span>Min {historyStats.min} dBm</span>
                    </div>
                </div>

                {/* Direct Actions Deck */}
                <div className="space-y-2">
                    <div className="grid grid-cols-2 gap-2">
                        <button
                            type="button"
                            onClick={() =>
                                navigate(
                                    `/audit?bssid=${encodeURIComponent(ap.bssid)}&ch=${ap.channel}`
                                )
                            }
                            className="h-9 px-3 rounded-md bg-signal-warn text-surface-0 font-semibold text-xs hover:brightness-110 transition-all inline-flex items-center justify-center gap-1.5 cursor-pointer"
                        >
                            <ShieldAlert className="w-3.5 h-3.5" />
                            Audit AP
                        </button>
                        <button
                            type="button"
                            onClick={() =>
                                navigate(
                                    `/hunt?bssid=${encodeURIComponent(ap.bssid)}&ch=${ap.channel}`
                                )
                            }
                            className="h-9 px-3 rounded-md bg-danger/15 hover:bg-danger hover:text-danger-foreground border border-danger/45 text-danger font-medium text-xs transition-colors inline-flex items-center justify-center gap-1.5 cursor-pointer"
                        >
                            <Crosshair className="w-3.5 h-3.5" />
                            Hunt RSSI
                        </button>
                    </div>

                    <div className="grid grid-cols-2 gap-2">
                        <button
                            type="button"
                            onClick={() => void onLockChannel(isLockedToThis ? null : ap.channel)}
                            className={cn(
                                "h-8 px-2.5 rounded-md font-mono text-[11px] border transition-colors inline-flex items-center justify-center gap-1.5 cursor-pointer",
                                isLockedToThis
                                    ? "bg-signal-warn/15 border-signal-warn/45 text-signal-warn hover:bg-signal-warn/25"
                                    : "bg-surface-2 hover:bg-surface-3 border-border-strong text-foreground"
                            )}
                        >
                            {isLockedToThis ? (
                                <>
                                    <Unlock className="w-3 h-3" />
                                    Unlock CH {ap.channel}
                                </>
                            ) : (
                                <>
                                    <Lock className="w-3 h-3 text-primary" />
                                    Lock CH {ap.channel}
                                </>
                            )}
                        </button>

                        <button
                            type="button"
                            disabled={deauthBusy}
                            onClick={() => void handleQuickDeauth()}
                            className={cn(
                                "h-8 px-2.5 rounded-md font-mono text-[11px] border transition-colors inline-flex items-center justify-center gap-1.5 cursor-pointer disabled:opacity-50",
                                deauthArmed
                                    ? "bg-danger text-danger-foreground border-danger font-semibold"
                                    : "bg-surface-2 hover:bg-danger/15 border-border-strong hover:border-danger/45 text-muted-foreground hover:text-danger"
                            )}
                        >
                            {deauthBusy ? (
                                <Loader2 className="w-3 h-3 animate-spin" />
                            ) : (
                                <Send className="w-3 h-3" />
                            )}
                            {deauthBusy
                                ? "Sending…"
                                : deauthArmed
                                    ? "Confirm (3f)"
                                    : "Quick Deauth"}
                        </button>
                    </div>

                    {deauthStatus && (
                        <div
                            className={cn(
                                "px-2.5 py-2 rounded font-mono text-[10px] border flex items-center gap-1.5",
                                deauthStatus.ok
                                    ? "bg-signal-good/10 border-signal-good/30 text-signal-good"
                                    : "bg-danger/10 border-danger/30 text-danger"
                            )}
                        >
                            {deauthStatus.ok ? (
                                <CheckCircle2 className="w-3.5 h-3.5 shrink-0" />
                            ) : (
                                <AlertTriangle className="w-3.5 h-3.5 shrink-0" />
                            )}
                            <span className="break-words">{deauthStatus.text}</span>
                        </div>
                    )}
                </div>

                {/* RF Parameters & Raw Packet Activity */}
                <div className="space-y-2">
                    <div className="font-mono text-[10px] uppercase tracking-wider text-dim flex items-center gap-1.5">
                        <Radio className="w-3 h-3" />
                        RF &amp; Traffic Telemetry
                    </div>
                    <div className="grid grid-cols-2 gap-2 font-mono text-[11px] num-tabular">
                        <div className="p-2.5 rounded bg-surface-0 border border-border/70">
                            <div className="text-[10px] text-dim">Channel</div>
                            <div className="text-foreground font-semibold mt-0.5">
                                CH {ap.channel}
                                {geom.centerCh !== ap.channel ? ` (ctr ${geom.centerCh})` : ""}
                            </div>
                        </div>
                        <div className="p-2.5 rounded bg-surface-0 border border-border/70">
                            <div className="text-[10px] text-dim">Frequency</div>
                            <div className="text-foreground font-semibold mt-0.5">
                                {ap.frequency_mhz} MHz
                            </div>
                        </div>
                        <div className="p-2.5 rounded bg-surface-0 border border-border/70">
                            <div className="text-[10px] text-dim">Raw Data Frames</div>
                            <div className="text-primary font-semibold mt-0.5">
                                {(ap.data_frames ?? 0).toLocaleString()}
                            </div>
                        </div>
                        <div className="p-2.5 rounded bg-surface-0 border border-border/70">
                            <div className="text-[10px] text-dim">Observed Volume</div>
                            <div className="text-foreground font-semibold mt-0.5">
                                {formatTrafficBytes(ap.total_bytes ?? 0)}
                            </div>
                        </div>
                    </div>
                </div>

                {/* Channel Overlap / Interference */}
                <div className="space-y-2">
                    <div className="font-mono text-[10px] uppercase tracking-wider text-dim flex items-center justify-between">
                        <span className="inline-flex items-center gap-1.5">
                            <Layers className="w-3 h-3" />
                            Spectrum Overlap
                        </span>
                        <span className="text-muted-foreground">
                            {overlap.coChannel.length} co-ch · {overlap.adjacent.length} adj
                        </span>
                    </div>
                    {overlap.coChannel.length === 0 && overlap.adjacent.length === 0 ? (
                        <div className="p-2.5 rounded bg-signal-good/8 border border-signal-good/25 font-mono text-[11px] text-signal-good">
                            Clean channel — zero overlapping APs detected.
                        </div>
                    ) : (
                        <div className="rounded bg-surface-0 border border-border/70 divide-y divide-border/50 max-h-28 overflow-y-auto">
                            {[...overlap.coChannel, ...overlap.adjacent].slice(0, 6).map((other) => (
                                <button
                                    key={other.bssid}
                                    type="button"
                                    onClick={() => onSelectOtherAp(other.bssid)}
                                    className="w-full px-2.5 py-1.5 text-left hover:bg-surface-2 transition-colors flex items-center justify-between gap-2 font-mono text-[10px] cursor-pointer"
                                >
                                    <span className="truncate text-foreground">
                                        {other.ssid || "<hidden>"}
                                    </span>
                                    <span className="shrink-0 text-muted-foreground num-tabular">
                                        CH {other.channel} · {other.rssi} dBm
                                    </span>
                                </button>
                            ))}
                        </div>
                    )}
                </div>

                {/* Observed Active Client Stations */}
                <div className="space-y-2">
                    <div className="font-mono text-[10px] uppercase tracking-wider text-dim flex items-center justify-between">
                        <span className="inline-flex items-center gap-1.5">
                            <Users className="w-3 h-3" />
                            Observed Stations
                        </span>
                        <span className="text-primary num-tabular">{ap.client_count ?? 0}</span>
                    </div>
                    {ap.clients && ap.clients.length > 0 ? (
                        <div className="rounded bg-surface-0 border border-border/70 divide-y divide-border/50 max-h-32 overflow-y-auto">
                            {ap.clients.map((mac) => (
                                <div
                                    key={mac}
                                    className="px-2.5 py-1.5 flex items-center justify-between gap-2 font-mono text-[10px]"
                                >
                                    <span className="text-foreground num-tabular">{mac}</span>
                                    <span className="text-dim truncate max-w-[110px]">
                                        {lookupVendor(mac)}
                                    </span>
                                </div>
                            ))}
                        </div>
                    ) : (
                        <div className="p-2.5 rounded bg-surface-0 border border-border/60 font-mono text-[10px] text-dim">
                            No client data frames seen yet. Lock to CH {ap.channel} to observe active stations.
                        </div>
                    )}
                </div>
            </div>
        </div>
    );
}
