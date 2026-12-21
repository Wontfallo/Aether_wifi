import { useState, useEffect } from "react";
import { useNavigate } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import {
    SlidersHorizontal,
    RefreshCw,
    Wifi,
    WifiOff,
    Radio,
    AlertTriangle,
    CheckCircle2,
    Network,
    Stethoscope,
    Check,
    X,
} from "lucide-react";
import {
    formatTauriError,
    isTauriRuntime,
    type InterfaceModeResult,
} from "../types/capture";
import { useBeaconCapture } from "../hooks/useBeaconCapture";
import { cn } from "../components/ui/tooltip";

export function SettingsPage() {
    const navigate = useNavigate();
    const {
        interfaces,
        isRefreshingInterfaces,
        refreshInterfaces,
        selectedInterface,
        setSelectedInterface,
        isCapturing,
        stopCapture,
    } = useBeaconCapture();

    const [toggleLoading, setToggleLoading] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [lastResult, setLastResult] = useState<InterfaceModeResult | null>(null);

    useEffect(() => {
        void refreshInterfaces();
    }, [refreshInterfaces]);

    const handleToggleMode = async (ifaceName: string) => {
        if (!isTauriRuntime()) {
            setError("Interface mode control requires the native Tauri backend.");
            return;
        }
        setToggleLoading(ifaceName);
        setError(null);
        setLastResult(null);

        try {
            // Stop active capture on this interface cleanly before bouncing the link
            if (isCapturing && selectedInterface === ifaceName) {
                await stopCapture();
            }

            const result = await invoke<InterfaceModeResult>("toggle_interface_mode", {
                interfaceName: ifaceName,
            });
            setLastResult(result);
            await refreshInterfaces();
        } catch (err: unknown) {
            setError(formatTauriError(err));
        } finally {
            setToggleLoading(null);
        }
    };

    const wireless = interfaces.filter((i) => i.is_wireless);
    const wired = interfaces.filter((i) => !i.is_wireless);

    return (
        <div className="h-full min-h-0 flex flex-col gap-4">
            {/* Header */}
            <div className="flex flex-wrap items-center justify-between gap-3 shrink-0">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground flex items-center gap-2.5">
                        <SlidersHorizontal className="w-5 h-5 text-primary" />
                        Adapters &amp; Interfaces
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        Choose the active sniffing adapter and toggle Managed ↔ Monitor mode
                    </p>
                </div>

                <button
                    type="button"
                    onClick={() => void refreshInterfaces()}
                    disabled={isRefreshingInterfaces}
                    className="h-9 px-3.5 rounded-md bg-surface-2 hover:bg-surface-3 border border-border-strong text-foreground text-xs font-medium inline-flex items-center gap-2 transition-colors cursor-pointer disabled:opacity-50"
                >
                    <RefreshCw
                        className={cn("w-3.5 h-3.5", isRefreshingInterfaces && "animate-spin")}
                    />
                    Refresh Interfaces
                </button>
            </div>

            {/* Result & Error Banners */}
            {lastResult && (
                <div
                    className={cn(
                        "px-3.5 py-2.5 rounded-lg font-mono text-xs flex items-center gap-2.5 border shrink-0",
                        lastResult.success
                            ? "border-signal-good/40 bg-signal-good/10 text-signal-good"
                            : "border-danger/40 bg-danger/10 text-danger"
                    )}
                >
                    {lastResult.success ? (
                        <CheckCircle2 className="w-4 h-4 shrink-0" />
                    ) : (
                        <AlertTriangle className="w-4 h-4 shrink-0" />
                    )}
                    <span className="flex-1">{lastResult.message}</span>
                    <button
                        type="button"
                        onClick={() => setLastResult(null)}
                        aria-label="Dismiss status"
                        className="p-1 rounded hover:bg-white/10 cursor-pointer"
                    >
                        <X className="w-3.5 h-3.5" />
                    </button>
                </div>
            )}

            {error && (
                <div
                    role="alert"
                    className="px-3.5 py-2.5 rounded-lg border border-danger/40 bg-danger/10 text-danger font-mono text-xs flex items-center gap-2.5 shrink-0"
                >
                    <AlertTriangle className="w-4 h-4 shrink-0" />
                    <span className="flex-1">{error}</span>
                    <button
                        type="button"
                        onClick={() => setError(null)}
                        aria-label="Dismiss error"
                        className="p-1 rounded hover:bg-danger/20 cursor-pointer"
                    >
                        <X className="w-3.5 h-3.5" />
                    </button>
                </div>
            )}

            <div className="flex-1 min-h-0 overflow-y-auto space-y-6 pr-1">
                {/* Wireless Adapters */}
                <section className="space-y-3">
                    <div className="flex items-center justify-between">
                        <h2 className="font-mono text-xs uppercase tracking-wider text-muted-foreground flex items-center gap-2">
                            <Wifi className="w-3.5 h-3.5 text-primary" />
                            Wireless Adapters ({wireless.length})
                        </h2>
                    </div>

                    {wireless.length === 0 ? (
                        <div className="panel p-8 text-center flex flex-col items-center">
                            <WifiOff className="w-8 h-8 text-dim mb-3" />
                            <h3 className="font-display text-sm font-semibold text-foreground">
                                No wireless adapters detected
                            </h3>
                            <p className="text-xs text-muted-foreground mt-1 max-w-sm">
                                On WSL2, attach a USB WiFi adapter via usbipd-win, or verify driver status in Environment Doctor.
                            </p>
                            <button
                                type="button"
                                onClick={() => navigate("/doctor")}
                                className="mt-4 h-8 px-3.5 rounded-md bg-surface-2 hover:bg-surface-3 border border-border-strong text-xs text-foreground inline-flex items-center gap-1.5 cursor-pointer"
                            >
                                <Stethoscope className="w-3.5 h-3.5 text-signal-good" />
                                Open Environment Doctor
                            </button>
                        </div>
                    ) : (
                        <div className="space-y-2.5">
                            {wireless.map((iface) => {
                                const isSelected = selectedInterface === iface.name;
                                const isMonitor = iface.mode === "monitor";
                                const isToggling = toggleLoading === iface.name;

                                return (
                                    <div
                                        key={iface.name}
                                        className={cn(
                                            "panel p-4 flex flex-wrap items-center justify-between gap-4 transition-colors",
                                            isSelected && "border-primary/50"
                                        )}
                                    >
                                        <div className="flex items-center gap-3.5 min-w-0">
                                            <div
                                                className={cn(
                                                    "w-10 h-10 rounded-lg border flex items-center justify-center shrink-0",
                                                    isMonitor
                                                        ? "bg-signal-good/12 border-signal-good/30 text-signal-good"
                                                        : "bg-surface-2 border-border text-primary"
                                                )}
                                            >
                                                <Radio className="w-5 h-5" />
                                            </div>
                                            <div className="min-w-0">
                                                <div className="flex flex-wrap items-center gap-2">
                                                    <span className="font-mono text-sm font-bold text-foreground">
                                                        {iface.name}
                                                    </span>
                                                    <span
                                                        className={cn(
                                                            "font-mono text-[10px] uppercase tracking-wider px-2 py-0.5 rounded border",
                                                            isMonitor
                                                                ? "bg-signal-good/12 text-signal-good border-signal-good/30"
                                                                : "bg-signal-warn/12 text-signal-warn border-signal-warn/30"
                                                        )}
                                                    >
                                                        {iface.mode}
                                                    </span>
                                                    <span
                                                        className={cn(
                                                            "font-mono text-[10px] px-1.5 py-0.5 rounded",
                                                            iface.is_up
                                                                ? "text-signal-good bg-surface-0"
                                                                : "text-dim bg-surface-0"
                                                        )}
                                                    >
                                                        {iface.is_up ? "UP" : "DOWN"}
                                                    </span>
                                                </div>
                                                <div className="font-mono text-[11px] text-muted-foreground mt-1 flex flex-wrap gap-x-4 gap-y-0.5">
                                                    {iface.mac_address && (
                                                        <span>MAC {iface.mac_address}</span>
                                                    )}
                                                    {iface.driver && (
                                                        <span>Driver {iface.driver}</span>
                                                    )}
                                                    {iface.phy && <span>{iface.phy}</span>}
                                                </div>
                                            </div>
                                        </div>

                                        <div className="flex items-center gap-2 shrink-0">
                                            <button
                                                type="button"
                                                disabled={isCapturing || isSelected}
                                                onClick={() => setSelectedInterface(iface.name)}
                                                className={cn(
                                                    "h-8 px-3 rounded-md font-mono text-[11px] border transition-colors inline-flex items-center gap-1.5 cursor-pointer disabled:cursor-default",
                                                    isSelected
                                                        ? "bg-primary/15 border-primary/40 text-primary"
                                                        : "bg-surface-2 hover:bg-surface-3 border-border text-muted-foreground hover:text-foreground disabled:opacity-40"
                                                )}
                                            >
                                                {isSelected && <Check className="w-3.5 h-3.5" />}
                                                {isSelected ? "Active Interface" : "Select"}
                                            </button>

                                            <button
                                                type="button"
                                                onClick={() => void handleToggleMode(iface.name)}
                                                disabled={isToggling}
                                                className={cn(
                                                    "h-8 px-3 rounded-md font-mono text-[11px] border transition-colors inline-flex items-center gap-1.5 cursor-pointer disabled:opacity-50",
                                                    isMonitor
                                                        ? "bg-surface-2 hover:bg-surface-3 border-border-strong text-foreground"
                                                        : "bg-signal-good/15 hover:bg-signal-good hover:text-surface-0 border-signal-good/45 text-signal-good font-medium"
                                                )}
                                            >
                                                {isToggling && (
                                                    <RefreshCw className="w-3 h-3 animate-spin" />
                                                )}
                                                {isToggling
                                                    ? "Switching…"
                                                    : isMonitor
                                                        ? "Switch to Managed"
                                                        : "Enable Monitor Mode"}
                                            </button>
                                        </div>
                                    </div>
                                );
                            })}
                        </div>
                    )}
                </section>

                {/* Other / Wired Interfaces */}
                {wired.length > 0 && (
                    <section className="space-y-2.5">
                        <h2 className="font-mono text-xs uppercase tracking-wider text-dim flex items-center gap-2">
                            <Network className="w-3.5 h-3.5" />
                            Other System Interfaces ({wired.length})
                        </h2>
                        <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
                            {wired.map((iface) => (
                                <div
                                    key={iface.name}
                                    className="panel px-3.5 py-3 flex items-center gap-3 opacity-75"
                                >
                                    <div className="w-8 h-8 rounded-md bg-surface-2 border border-border flex items-center justify-center text-muted-foreground shrink-0">
                                        <Network className="w-4 h-4" />
                                    </div>
                                    <div className="min-w-0 flex-1">
                                        <div className="flex items-center gap-2">
                                            <span className="font-mono text-xs font-medium text-foreground">
                                                {iface.name}
                                            </span>
                                            <span className="font-mono text-[10px] text-dim">
                                                {iface.is_up ? "UP" : "DOWN"}
                                            </span>
                                        </div>
                                        <div className="font-mono text-[10px] text-muted-foreground flex gap-3 mt-0.5 truncate">
                                            {iface.mac_address && <span>{iface.mac_address}</span>}
                                            {iface.driver && <span>{iface.driver}</span>}
                                        </div>
                                    </div>
                                </div>
                            ))}
                        </div>
                    </section>
                )}
            </div>
        </div>
    );
}
