import {
    Play,
    Square,
    Loader2,
    Radio,
    Lock,
    Shuffle,
    AlertTriangle,
    X,
    Wifi,
    Trash2,
} from "lucide-react";
import { useBeaconCapture } from "../../hooks/useBeaconCapture";
import { cn } from "../ui/tooltip";

const QUICK_CHANNELS = [1, 6, 11, 36, 40, 44, 48, 149, 153, 157, 161];

export function TopTelemetryBar() {
    const {
        beacons,
        isCapturing,
        isTransitioning,
        selectedInterface,
        setSelectedInterface,
        interfaces,
        channelLock,
        currentChannel,
        setChannelLock,
        packetsPerSec,
        error,
        clearError,
        clearBeacons,
        startCapture,
        stopCapture,
    } = useBeaconCapture();

    const wirelessIfaces = interfaces.filter((i) => i.is_wireless);
    const activeIfaceMeta = interfaces.find((i) => i.name === selectedInterface);
    const isMonitorMode = activeIfaceMeta?.mode === "monitor";

    const handleToggleCapture = () => {
        if (isTransitioning) return;
        if (isCapturing) {
            void stopCapture();
        } else {
            void startCapture(selectedInterface);
        }
    };

    const channelOptions = channelLock && !QUICK_CHANNELS.includes(channelLock)
        ? [channelLock, ...QUICK_CHANNELS].sort((a, b) => a - b)
        : QUICK_CHANNELS;

    return (
        <div className="shrink-0 z-30">
            <header className="h-14 px-4 lg:px-6 bg-surface-1 border-b border-border flex items-center justify-between gap-3">
                {/* Left: Adapter Selector + Channel Tuner */}
                <div className="flex items-center gap-2.5 min-w-0">
                    {/* Adapter Selector */}
                    <div className="flex items-center gap-2 bg-surface-0 border border-border rounded-md px-2.5 h-9">
                        <Wifi
                            className={cn(
                                "w-3.5 h-3.5 shrink-0",
                                isMonitorMode ? "text-signal-good" : "text-muted-foreground"
                            )}
                        />
                        <label htmlFor="aether-iface-select" className="sr-only">
                            Active wireless interface
                        </label>
                        <select
                            id="aether-iface-select"
                            value={selectedInterface}
                            disabled={isCapturing || isTransitioning}
                            onChange={(e) => setSelectedInterface(e.target.value)}
                            className="bg-transparent text-xs font-mono font-medium text-foreground focus:outline-none cursor-pointer disabled:opacity-60 disabled:cursor-not-allowed pr-1"
                        >
                            {wirelessIfaces.length === 0 ? (
                                <option value={selectedInterface} className="bg-surface-1 text-foreground">
                                    {selectedInterface}
                                </option>
                            ) : (
                                wirelessIfaces.map((iface) => (
                                    <option
                                        key={iface.name}
                                        value={iface.name}
                                        className="bg-surface-1 text-foreground"
                                    >
                                        {iface.name}
                                    </option>
                                ))
                            )}
                        </select>
                        {activeIfaceMeta && (
                            <span
                                className={cn(
                                    "text-[10px] font-mono uppercase tracking-wider px-1.5 py-0.5 rounded font-semibold",
                                    isMonitorMode
                                        ? "bg-signal-good/15 text-signal-good"
                                        : "bg-signal-warn/15 text-signal-warn"
                                )}
                            >
                                {isMonitorMode ? "MON" : activeIfaceMeta.mode === "managed" ? "MGD" : "UNK"}
                            </span>
                        )}
                    </div>

                    {/* Channel Lock / Auto-Hop Control */}
                    <div className="hidden sm:flex items-center gap-1.5 bg-surface-0 border border-border rounded-md px-2.5 h-9">
                        {channelLock ? (
                            <Lock className="w-3.5 h-3.5 text-signal-warn shrink-0" />
                        ) : (
                            <Shuffle className="w-3.5 h-3.5 text-primary shrink-0" />
                        )}
                        <label htmlFor="aether-channel-select" className="sr-only">
                            Channel lock
                        </label>
                        <select
                            id="aether-channel-select"
                            value={channelLock ?? 0}
                            onChange={(e) => {
                                const val = Number(e.target.value);
                                void setChannelLock(val > 0 ? val : null);
                            }}
                            className="bg-transparent text-xs font-mono text-foreground focus:outline-none cursor-pointer pr-1"
                        >
                            <option value={0} className="bg-surface-1 text-foreground">
                                Auto-Hop{isCapturing && currentChannel > 0 ? ` (CH ${currentChannel})` : ""}
                            </option>
                            {channelOptions.map((ch) => (
                                <option key={ch} value={ch} className="bg-surface-1 text-foreground">
                                    Lock CH {ch}
                                </option>
                            ))}
                        </select>
                    </div>
                </div>

                {/* Right: Live Telemetry Readout + Capture Trigger */}
                <div className="flex items-center gap-3 shrink-0">
                    {/* Live Telemetry Pill */}
                    <div className="hidden md:flex items-center gap-4 px-3 h-9 rounded-md bg-surface-0 border border-border font-mono text-xs num-tabular">
                        <div className="flex items-center gap-1.5">
                            <span
                                className={cn(
                                    "w-2 h-2 rounded-full",
                                    isCapturing ? "bg-signal-good live-dot" : "bg-dim"
                                )}
                            />
                            <span className={isCapturing ? "text-foreground font-medium" : "text-muted-foreground"}>
                                {isCapturing ? "LIVE" : "IDLE"}
                            </span>
                        </div>
                        <div className="h-3.5 w-px bg-border" />
                        <div className="flex items-center gap-1.5 text-muted-foreground">
                            <span>AP</span>
                            <span className="text-foreground font-semibold">{beacons.size}</span>
                        </div>
                        <div className="h-3.5 w-px bg-border" />
                        <div className="flex items-center gap-1.5 text-muted-foreground">
                            <Radio className="w-3 h-3 text-primary" />
                            <span className="text-foreground font-semibold">{packetsPerSec}</span>
                            <span className="text-[10px] text-dim">fps</span>
                        </div>
                    </div>

                    {/* Clear Table Button (only when beacons exist) */}
                    {beacons.size > 0 && (
                        <button
                            type="button"
                            onClick={clearBeacons}
                            title="Clear discovered networks"
                            className="h-9 px-2.5 rounded-md bg-surface-2 hover:bg-surface-3 border border-border text-muted-foreground hover:text-foreground transition-colors flex items-center gap-1.5 text-xs cursor-pointer"
                        >
                            <Trash2 className="w-3.5 h-3.5" />
                            <span className="hidden xl:inline">Clear</span>
                        </button>
                    )}

                    {/* Primary Capture Control */}
                    <button
                        type="button"
                        onClick={handleToggleCapture}
                        disabled={isTransitioning}
                        className={cn(
                            "h-9 px-4 rounded-md font-medium text-xs tracking-wide transition-colors flex items-center gap-2 cursor-pointer disabled:opacity-60 disabled:cursor-wait",
                            isCapturing
                                ? "bg-danger/15 border border-danger/60 text-danger hover:bg-danger hover:text-danger-foreground"
                                : "bg-primary text-primary-foreground font-semibold hover:bg-primary-hover"
                        )}
                    >
                        {isTransitioning ? (
                            <Loader2 className="w-3.5 h-3.5 animate-spin" />
                        ) : isCapturing ? (
                            <Square className="w-3.5 h-3.5 fill-current" />
                        ) : (
                            <Play className="w-3.5 h-3.5 fill-current" />
                        )}
                        <span>
                            {isTransitioning
                                ? isCapturing
                                    ? "Stopping…"
                                    : "Starting…"
                                : isCapturing
                                    ? "Stop Capture"
                                    : "Start Capture"}
                        </span>
                    </button>
                </div>
            </header>

            {/* Non-blocking Global Error Banner */}
            {error && (
                <div
                    role="alert"
                    className="px-4 lg:px-6 py-2.5 bg-danger/12 border-b border-danger/35 text-danger flex items-center gap-2.5 text-xs font-mono"
                >
                    <AlertTriangle className="w-4 h-4 shrink-0" />
                    <span className="flex-1 truncate" title={error}>
                        {error}
                    </span>
                    <button
                        type="button"
                        onClick={clearError}
                        aria-label="Dismiss error"
                        className="p-1 rounded hover:bg-danger/20 transition-colors cursor-pointer"
                    >
                        <X className="w-3.5 h-3.5" />
                    </button>
                </div>
            )}
        </div>
    );
}
