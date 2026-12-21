import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
    Activity,
    AlertTriangle,
    Brain,
    Check,
    Clock,
    Copy,
    Eye,
    Ghost,
    KeyRound,
    Loader2,
    Play,
    Plus,
    Radio,
    Shield,
    Square,
    Wifi,
    WifiOff,
    X,
} from "lucide-react";
import {
    formatTauriError,
    isTauriRuntime,
    type BeaconFrame,
    type EnvironmentInfo,
    type NetworkInterface,
    type PwnagotchiStartResult,
    type PwnagotchiStatusEvent,
} from "../../types/capture";
import { cn } from "../ui/tooltip";

interface PwnagotchiPanelProps {
    interfaceName: string;
    onInterfaceChange: (name: string) => void;
    interfaces: NetworkInterface[];
    discoveredBeacons: BeaconFrame[];
    envInfo: EnvironmentInfo | null;
    disabled?: boolean;
    onLootChanged?: () => void;
    onRunningChange?: (running: boolean) => void;
}

const WHITELIST_STORAGE_KEY = "aether.pwnagotchi.whitelist";

function formatBytes(bytes: number): string {
    if (!bytes || bytes <= 0) return "0 B";
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatElapsed(seconds: number): string {
    if (!seconds || seconds < 0) return "0s";
    const s = Math.floor(seconds);
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    if (h > 0) return `${h}h ${m}m ${r}s`;
    if (m > 0) return `${m}m ${r}s`;
    return `${r}s`;
}

function normalizeMacInput(raw: string): string | null {
    const clean = raw.trim().toUpperCase();
    if (/^([0-9A-F]{2}:){5}[0-9A-F]{2}$/.test(clean)) return clean;
    if (/^([0-9A-F]{2}-){5}[0-9A-F]{2}$/.test(clean)) return clean.replace(/-/g, ":");
    const hex = clean.replace(/[^0-9A-F]/g, "");
    if (hex.length === 12) {
        return (hex.match(/.{2}/g) ?? []).join(":");
    }
    return null;
}

function parseChannels(raw: string): number[] {
    const out: number[] = [];
    for (const token of raw.split(/[\s,;]+/)) {
        const value = Number(token);
        if (!token.trim() || !Number.isFinite(value)) continue;
        const ch = Math.trunc(value);
        if (ch > 0 && ch <= 233 && !out.includes(ch)) out.push(ch);
    }
    return out;
}

const MOOD_STYLE: Record<string, { label: string; color: string }> = {
    intense: { label: "Intense — new hash!", color: "text-signal-warn" },
    happy: { label: "Happy — hash captured", color: "text-signal-good" },
    awake: { label: "Awake — scanning", color: "text-primary" },
    bored: { label: "Bored — waiting for activity", color: "text-muted-foreground" },
    sad: { label: "Sad — error", color: "text-danger" },
};

export function PwnagotchiPanel({
    interfaceName,
    onInterfaceChange,
    interfaces,
    discoveredBeacons,
    envInfo,
    disabled = false,
    onLootChanged,
    onRunningChange,
}: PwnagotchiPanelProps) {
    const [active, setActive] = useState(true);
    const [whitelist, setWhitelist] = useState<string[]>(() => {
        try {
            const raw = window.localStorage.getItem(WHITELIST_STORAGE_KEY);
            if (raw) {
                const parsed = JSON.parse(raw);
                if (Array.isArray(parsed)) {
                    return parsed.filter((v): v is string => typeof v === "string");
                }
            }
        } catch {
            // ignore storage errors
        }
        return [];
    });
    const [whitelistInput, setWhitelistInput] = useState("");
    const [channelDwellSecs, setChannelDwellSecs] = useState(5);
    const [reconTimeSecs, setReconTimeSecs] = useState(30);
    const [channelsInput, setChannelsInput] = useState("");
    const [status, setStatus] = useState<PwnagotchiStatusEvent | null>(null);
    const [running, setRunning] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [copiedPath, setCopiedPath] = useState<string | null>(null);

    useEffect(() => {
        onRunningChange?.(running);
    }, [running, onRunningChange]);

    useEffect(() => {
        try {
            window.localStorage.setItem(
                WHITELIST_STORAGE_KEY,
                JSON.stringify(whitelist)
            );
        } catch {
            // ignore storage errors
        }
    }, [whitelist]);

    // Listen for live Pwnagotchi status events.
    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        let unlisten: UnlistenFn | null = null;
        listen<PwnagotchiStatusEvent>("pwnagotchi-status", (event) => {
            if (cancelled) return;
            const next = event.payload;
            setStatus(next);
            if (["complete", "stopped", "error"].includes(next.phase) || !next.running) {
                setRunning(false);
                onLootChanged?.();
            }
            if (next.phase === "error") {
                setError(next.message);
            }
        }).then((fn) => {
            if (cancelled) fn();
            else unlisten = fn;
        });
        return () => {
            cancelled = true;
            if (unlisten) unlisten();
        };
    }, [onLootChanged]);

    const wirelessIfaces = useMemo(
        () => interfaces.filter((i) => i.is_wireless),
        [interfaces]
    );

    const hcxReady = Boolean(
        envInfo?.tools.hcxdumptool && envInfo?.tools.hcxpcapngtool
    );
    const busy = disabled || running;

    const addWhitelist = useCallback(
        (raw: string) => {
            const mac = normalizeMacInput(raw);
            if (!mac) {
                setError(
                    "Enter a BSSID MAC address like AA:BB:CC:DD:EE:FF (hcxdumptool filters whitelisted APs by MAC)."
                );
                return;
            }
            setError(null);
            setWhitelist((prev) =>
                prev.includes(mac) ? prev : [...prev, mac]
            );
            setWhitelistInput("");
        },
        []
    );

    const removeWhitelist = useCallback((mac: string) => {
        setWhitelist((prev) => prev.filter((m) => m !== mac));
    }, []);

    const discoveredCandidates = useMemo(() => {
        const list = [...discoveredBeacons]
            .filter((b) => b.security && b.security !== "Open")
            .sort((a, b) => b.rssi - a.rssi);
        const result: BeaconFrame[] = [];
        const seen = new Set<string>();
        for (const beacon of list) {
            const mac = normalizeMacInput(beacon.bssid);
            if (!mac || seen.has(mac) || whitelist.includes(mac)) continue;
            seen.add(mac);
            result.push(beacon);
            if (result.length >= 6) break;
        }
        return result;
    }, [discoveredBeacons, whitelist]);

    const handleStart = useCallback(async () => {
        if (!interfaceName.trim()) {
            setError("Select a monitor/wireless interface first.");
            return;
        }
        if (!isTauriRuntime()) {
            setError("Pwnagotchi mode requires the native Tauri backend.");
            return;
        }
        setError(null);
        setRunning(true);
        setStatus(null);
        try {
            const result = await invoke<PwnagotchiStartResult>(
                "start_pwnagotchi",
                {
                    request: {
                        interface: interfaceName.trim(),
                        active,
                        whitelistBssids: whitelist,
                        channels: parseChannels(channelsInput),
                        channelDwellSecs,
                        reconTimeSecs,
                    },
                }
            );
            if (!result.success) {
                setError(result.message);
                setRunning(false);
            }
        } catch (err: unknown) {
            setError(formatTauriError(err));
            setRunning(false);
        }
    }, [
        interfaceName,
        active,
        whitelist,
        channelsInput,
        channelDwellSecs,
        reconTimeSecs,
    ]);

    const handleStop = useCallback(async () => {
        if (!isTauriRuntime()) {
            setRunning(false);
            return;
        }
        try {
            await invoke("stop_pwnagotchi");
        } catch (err: unknown) {
            setError(formatTauriError(err));
        }
    }, []);

    const copyPath = (path: string) => {
        navigator.clipboard.writeText(path).then(() => {
            setCopiedPath(path);
            window.setTimeout(
                () => setCopiedPath((c) => (c === path ? null : c)),
                1500
            );
        });
    };

    const mood = MOOD_STYLE[status?.mood ?? "awake"] ?? MOOD_STYLE.awake;
    const face = status?.face ?? "(◕‿‿◕)";
    const phase = status?.phase ?? (running ? "setup" : "idle");
    const capturePath = status?.capture_path ?? null;
    const hashPath = status?.hash_path ?? null;
    const runningNow = running || Boolean(status?.running);

    return (
        <div className="h-full min-h-0 grid grid-cols-1 lg:grid-cols-12 gap-4">
            {/* LEFT: Pwnagotchi configuration */}
            <div className="panel lg:col-span-4 p-4 flex flex-col gap-4 overflow-y-auto">
                <div className="flex items-center justify-between border-b border-border pb-2.5">
                    <div>
                        <h2 className="font-mono text-xs uppercase tracking-wider text-primary font-semibold flex items-center gap-2">
                            <Ghost className="w-4 h-4" />
                            Pwnagotchi Mode
                        </h2>
                        <p className="font-mono text-[10px] text-dim mt-1 leading-snug">
                            jayofelony/pwnagotchi v2.9.2 playbook: assoc/PMKID +
                            deauth + passive sniff while hopping channels.
                        </p>
                    </div>
                    <span className="shrink-0 px-1.5 py-0.5 rounded bg-primary/12 border border-primary/40 text-primary font-mono text-[9px]">
                        v2.9.2
                    </span>
                </div>

                {/* Interface */}
                <div>
                    <label
                        htmlFor="pwn-iface"
                        className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                    >
                        Wireless Interface
                    </label>
                    {wirelessIfaces.length > 0 ? (
                        <select
                            id="pwn-iface"
                            value={interfaceName}
                            disabled={busy}
                            onChange={(e) => onInterfaceChange(e.target.value)}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono cursor-pointer disabled:opacity-50"
                        >
                            {wirelessIfaces.map((iface) => (
                                <option
                                    key={iface.name}
                                    value={iface.name}
                                    className="bg-surface-1"
                                >
                                    {iface.name} ({iface.mode})
                                </option>
                            ))}
                        </select>
                    ) : (
                        <input
                            id="pwn-iface"
                            type="text"
                            value={interfaceName}
                            disabled={busy}
                            onChange={(e) => onInterfaceChange(e.target.value)}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono disabled:opacity-50"
                        />
                    )}
                    <p className="mt-1 font-mono text-[10px] text-dim leading-snug">
                        hcxdumptool takes over the interface (monitor mode + MAC)
                        while running and restores it afterwards.
                    </p>
                </div>

                {/* Mode */}
                <div className="space-y-1.5">
                    <span className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                        Collection Mode
                    </span>
                    <div className="grid grid-cols-2 gap-2">
                        <button
                            type="button"
                            disabled={busy}
                            onClick={() => setActive(true)}
                            className={cn(
                                "rounded-md border px-2.5 py-2 text-left transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                active
                                    ? "border-primary/50 bg-primary/10"
                                    : "border-border bg-surface-0 hover:bg-surface-2"
                            )}
                        >
                            <span
                                className={cn(
                                    "font-mono text-[11px] font-semibold flex items-center gap-1.5",
                                    active ? "text-primary" : "text-foreground"
                                )}
                            >
                                <Radio className="w-3.5 h-3.5" />
                                Active Hunt
                            </span>
                            <span className="block font-mono text-[9px] text-dim leading-snug mt-1">
                                Assoc/PMKID + deauth + passive sniff while
                                hopping — full pwnagotchi playbook.
                            </span>
                        </button>
                        <button
                            type="button"
                            disabled={busy}
                            onClick={() => setActive(false)}
                            className={cn(
                                "rounded-md border px-2.5 py-2 text-left transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed",
                                !active
                                    ? "border-primary/50 bg-primary/10"
                                    : "border-border bg-surface-0 hover:bg-surface-2"
                            )}
                        >
                            <span
                                className={cn(
                                    "font-mono text-[11px] font-semibold flex items-center gap-1.5",
                                    !active ? "text-primary" : "text-foreground"
                                )}
                            >
                                <Eye className="w-3.5 h-3.5" />
                                Passive Sniff
                            </span>
                            <span className="block font-mono text-[9px] text-dim leading-snug mt-1">
                                Listen-only while hopping: no association,
                                disassociation/deauth, or probe-response
                                transmissions.
                            </span>
                        </button>
                    </div>
                </div>

                {/* Whitelist */}
                <div className="space-y-1.5">
                    <div className="flex items-center justify-between">
                        <span className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground flex items-center gap-1.5">
                            <Shield className="w-3 h-3" />
                            Whitelist ({whitelist.length})
                        </span>
                        <span className="font-mono text-[9px] text-dim">
                            BPF protection filter
                        </span>
                    </div>
                    <div className="flex gap-1.5">
                        <input
                            type="text"
                            value={whitelistInput}
                            disabled={busy}
                            onChange={(e) =>
                                setWhitelistInput(e.target.value.toUpperCase())
                            }
                            onKeyDown={(e) => {
                                if (e.key === "Enter") {
                                    e.preventDefault();
                                    addWhitelist(whitelistInput);
                                }
                            }}
                            placeholder="AA:BB:CC:DD:EE:FF"
                            className="instrument-input flex-1 h-8 px-2.5 text-[11px] font-mono placeholder:text-dim uppercase disabled:opacity-50"
                        />
                        <button
                            type="button"
                            disabled={busy || !whitelistInput.trim()}
                            onClick={() => addWhitelist(whitelistInput)}
                            className="h-8 px-2.5 rounded border border-border-strong bg-surface-2 hover:bg-surface-3 text-foreground font-mono text-[10px] inline-flex items-center gap-1 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                            <Plus className="w-3 h-3" />
                            Add
                        </button>
                    </div>
                    {whitelist.length > 0 && (
                        <div className="flex flex-wrap gap-1 max-h-20 overflow-y-auto">
                            {whitelist.map((mac) => (
                                <span
                                    key={mac}
                                    className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-surface-0 border border-border font-mono text-[10px] text-muted-foreground"
                                >
                                    {mac}
                                    <button
                                        type="button"
                                        disabled={busy}
                                        onClick={() => removeWhitelist(mac)}
                                        aria-label={`Remove ${mac} from whitelist`}
                                        className="text-dim hover:text-danger cursor-pointer disabled:opacity-40"
                                    >
                                        <X className="w-2.5 h-2.5" />
                                    </button>
                                </span>
                            ))}
                        </div>
                    )}
                    <p className="font-mono text-[9px] text-dim leading-snug">
                        Whitelisted BSSIDs are compiled into an hcxdumptool BPF
                        protection filter so they are never deauthed or
                        association-attacked (excluded from hcxdumptool&apos;s
                        view/capture). With an empty whitelist, every network on
                        the monitored channel is passively recorded and actively
                        hunted.
                    </p>
                    {discoveredCandidates.length > 0 && (
                        <div className="rounded border border-border bg-surface-0 p-1.5 space-y-1">
                            <span className="block font-mono text-[9px] uppercase tracking-wider text-dim px-0.5">
                                Add discovered AP
                            </span>
                            {discoveredCandidates.map((ap) => (
                                <button
                                    key={ap.bssid}
                                    type="button"
                                    disabled={busy}
                                    onClick={() => addWhitelist(ap.bssid)}
                                    className="w-full text-left px-1.5 py-1 rounded hover:bg-surface-2 font-mono text-[10px] text-muted-foreground hover:text-foreground flex items-center justify-between gap-2 cursor-pointer disabled:opacity-40"
                                >
                                    <span className="truncate">
                                        {ap.ssid || "<hidden>"}{" "}
                                        <span className="text-dim">
                                            {ap.bssid}
                                        </span>
                                    </span>
                                    <Plus className="w-2.5 h-2.5 shrink-0" />
                                </button>
                            ))}
                        </div>
                    )}
                </div>

                {/* Timing / channels */}
                <div className="space-y-2">
                    <div className="grid grid-cols-2 gap-2.5">
                        <div>
                            <label
                                htmlFor="pwn-dwell"
                                className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground mb-1"
                            >
                                Dwell / channel (s)
                            </label>
                            <input
                                id="pwn-dwell"
                                type="number"
                                min={1}
                                max={60}
                                value={channelDwellSecs}
                                disabled={busy}
                                onChange={(e) =>
                                    setChannelDwellSecs(
                                        Math.max(
                                            1,
                                            Math.min(60, Number(e.target.value) || 5)
                                        )
                                    )
                                }
                                className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono num-tabular disabled:opacity-50"
                            />
                        </div>
                        <div>
                            <label
                                htmlFor="pwn-epoch"
                                className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground mb-1"
                            >
                                Epoch length (s)
                            </label>
                            <input
                                id="pwn-epoch"
                                type="number"
                                min={5}
                                max={300}
                                value={reconTimeSecs}
                                disabled={busy}
                                onChange={(e) =>
                                    setReconTimeSecs(
                                        Math.max(
                                            5,
                                            Math.min(300, Number(e.target.value) || 30)
                                        )
                                    )
                                }
                                className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono num-tabular disabled:opacity-50"
                            />
                        </div>
                    </div>
                    <div>
                        <label
                            htmlFor="pwn-channels"
                            className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground mb-1"
                        >
                            Channels (optional)
                        </label>
                        <input
                            id="pwn-channels"
                            type="text"
                            value={channelsInput}
                            disabled={busy}
                            onChange={(e) => setChannelsInput(e.target.value)}
                            placeholder="blank = all supported (e.g. 1,6,11,36)"
                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono placeholder:text-dim disabled:opacity-50"
                        />
                        <p className="mt-1 font-mono text-[9px] text-dim leading-snug">
                            Blank hops every frequency the adapter supports (like
                            pwnagotchi&apos;s <code>channels = []</code>).
                        </p>
                    </div>
                </div>

                {!hcxReady && envInfo && (
                    <div className="rounded border border-signal-warn/40 bg-signal-warn/10 px-2.5 py-2 font-mono text-[10px] text-signal-warn leading-relaxed flex items-start gap-2">
                        <AlertTriangle className="w-3.5 h-3.5 shrink-0 mt-0.5" />
                        <span>
                            hcxdumptool 7.x+ and hcxpcapngtool are required.
                            Install with{" "}
                            <span className="text-foreground">
                                sudo apt install hcxtools
                            </span>
                            .
                        </span>
                    </div>
                )}

                <div className="mt-auto pt-2 space-y-2">
                    {!runningNow ? (
                        <button
                            type="button"
                            disabled={busy || !interfaceName.trim() || !hcxReady}
                            onClick={() => void handleStart()}
                            className="w-full h-10 rounded-md bg-primary text-primary-foreground font-semibold text-xs tracking-wide hover:brightness-110 transition-all flex items-center justify-center gap-2 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                            <Play className="w-4 h-4" />
                            Start Pwnagotchi Mode
                        </button>
                    ) : (
                        <button
                            type="button"
                            onClick={() => void handleStop()}
                            className="w-full h-10 rounded-md bg-danger/15 border border-danger/50 text-danger hover:bg-danger hover:text-danger-foreground transition-colors font-mono text-xs flex items-center justify-center gap-2 cursor-pointer"
                        >
                            <Square className="w-3.5 h-3.5 fill-current" />
                            Stop &amp; Harvest Hashes
                        </button>
                    )}
                </div>
            </div>

            {/* RIGHT: live status / companion */}
            <div className="panel lg:col-span-8 flex flex-col min-h-[320px] overflow-hidden">
                <div className="px-4 py-3 border-b border-border flex flex-wrap items-center justify-between gap-2 shrink-0">
                    <div className="flex items-center gap-2">
                        <Brain className="w-4 h-4 text-primary" />
                        <h2 className="font-mono text-xs uppercase tracking-wider text-foreground font-semibold">
                            Live Companion
                        </h2>
                        <span
                            className={cn(
                                "font-mono text-[10px] px-2 py-0.5 rounded border",
                                phase === "error"
                                    ? "bg-danger/15 border-danger/40 text-danger"
                                    : runningNow
                                      ? "bg-signal-good/15 border-signal-good/40 text-signal-good"
                                      : phase === "stopped" || phase === "complete"
                                        ? "bg-surface-2 border-border text-muted-foreground"
                                        : "bg-primary/12 border-primary/40 text-primary"
                            )}
                        >
                            {phase}
                        </span>
                    </div>
                    {status && (
                        <div className="flex items-center gap-2 font-mono text-[10px] text-muted-foreground">
                            <span className="px-1.5 py-0.5 rounded bg-surface-0 border border-border">
                                {status.mode === "passive"
                                    ? "passive sniff"
                                    : "active hunt"}
                            </span>
                            <span>Epoch {status.epoch}</span>
                            <span className="num-tabular">
                                {formatElapsed(status.elapsed_secs)}
                            </span>
                        </div>
                    )}
                </div>

                <div className="flex-1 min-h-0 overflow-y-auto p-4 space-y-4">
                    {/* Face / message */}
                    <div className="rf-grid-bg rounded-lg border border-border p-4 flex flex-col sm:flex-row items-center gap-4">
                        <div className="shrink-0 w-24 h-24 rounded-xl bg-surface-0/80 border border-border-strong flex items-center justify-center">
                            <span
                                className={cn(
                                    "font-mono text-[20px] font-bold tracking-tight select-none",
                                    runningNow ? mood.color : "text-muted-foreground"
                                )}
                            >
                                {face}
                            </span>
                        </div>
                        <div className="min-w-0 flex-1 text-center sm:text-left">
                            <div
                                className={cn(
                                    "font-mono text-xs font-semibold",
                                    runningNow ? mood.color : "text-muted-foreground"
                                )}
                            >
                                {status?.mood
                                    ? mood.label
                                    : runningNow
                                      ? "Waking up…"
                                      : "Idle"}
                            </div>
                            <p className="font-mono text-[11px] text-foreground mt-1 leading-relaxed break-words">
                                {status?.message ??
                                    (runningNow
                                        ? "Arming Pwnagotchi mode…"
                                        : "Start Pwnagotchi mode to passively and actively collect handshakes/PMKIDs continuously.")}
                            </p>
                            {status?.last_event && (
                                <p className="font-mono text-[10px] text-dim mt-1.5 truncate">
                                    Last event: {status.last_event}
                                </p>
                            )}
                            {(status?.last_bssid || status?.last_pmkid) && (
                                <div className="flex flex-wrap items-center justify-center sm:justify-start gap-1.5 mt-2 font-mono text-[9px]">
                                    {status.last_bssid && (
                                        <span className="px-1.5 py-0.5 rounded bg-primary/12 border border-primary/35 text-primary">
                                            {status.last_essid || "AP"}{" "}
                                            {status.last_bssid}
                                        </span>
                                    )}
                                    {status.last_pmkid && (
                                        <span className="px-1.5 py-0.5 rounded bg-signal-good/12 border border-signal-good/35 text-signal-good">
                                            PMKID {status.last_pmkid.slice(0, 12)}…
                                        </span>
                                    )}
                                </div>
                            )}
                        </div>
                    </div>

                    {/* Stats */}
                    <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
                        {[
                            {
                                label: "Handshakes",
                                value: status?.handshakes_count ?? 0,
                                icon: Radio,
                                accent: "text-signal-good",
                            },
                            {
                                label: "PMKIDs",
                                value: status?.pmkids_count ?? 0,
                                icon: KeyRound,
                                accent: "text-primary",
                            },
                            {
                                label: "Total hashes",
                                value: status?.hashes_count ?? 0,
                                icon: Activity,
                                accent: "text-signal-warn",
                            },
                            {
                                label: "APs seen in loot",
                                value: status?.bssids_count ?? 0,
                                icon: Wifi,
                                accent: "text-foreground",
                            },
                            {
                                label: "Epoch",
                                value: status?.epoch ?? 0,
                                icon: Clock,
                                accent: "text-foreground",
                            },
                            {
                                label: "Elapsed",
                                value: formatElapsed(status?.elapsed_secs ?? 0),
                                icon: Loader2,
                                accent: "text-foreground",
                            },
                            {
                                label: "Capture size",
                                value: formatBytes(status?.captured_bytes ?? 0),
                                icon: Ghost,
                                accent: "text-foreground",
                            },
                            {
                                label: "Whitelist",
                                value: status?.whitelist_count ?? whitelist.length,
                                icon: Shield,
                                accent: "text-primary",
                            },
                        ].map((stat) => {
                            const Icon = stat.icon;
                            return (
                                <div
                                    key={stat.label}
                                    className="rounded-md border border-border bg-surface-0 p-2.5"
                                >
                                    <div className="flex items-center gap-1.5 font-mono text-[9px] uppercase tracking-wider text-dim">
                                        <Icon className="w-3 h-3" />
                                        {stat.label}
                                    </div>
                                    <div
                                        className={cn(
                                            "font-mono text-base font-semibold num-tabular mt-1",
                                            stat.accent
                                        )}
                                    >
                                        {stat.value}
                                    </div>
                                </div>
                            );
                        })}
                    </div>

                    {/* Outputs */}
                    <div className="rounded-md border border-border bg-surface-0 p-3 space-y-2">
                        <div className="flex items-center justify-between gap-2">
                            <span className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                                Collected Loot
                            </span>
                            <span className="font-mono text-[9px] text-dim">
                                {status?.parts ?? 0} capture part
                                {(status?.parts ?? 0) === 1 ? "" : "s"} ·{" "}
                                {runningNow
                                    ? "live capture"
                                    : "hashes ready for Loot Chest"}
                            </span>
                        </div>
                        {capturePath ? (
                            <div className="space-y-1.5">
                                <div className="flex items-center gap-2 font-mono text-[10px]">
                                    <span className="shrink-0 w-20 text-dim">
                                        Capture
                                    </span>
                                    <span
                                        className="flex-1 truncate text-foreground"
                                        title={capturePath}
                                    >
                                        {capturePath}
                                    </span>
                                    <button
                                        type="button"
                                        onClick={() => copyPath(capturePath)}
                                        className="shrink-0 p-1 rounded hover:bg-surface-2 text-muted-foreground hover:text-foreground cursor-pointer"
                                        title="Copy capture path"
                                    >
                                        {copiedPath === capturePath ? (
                                            <Check className="w-3 h-3 text-signal-good" />
                                        ) : (
                                            <Copy className="w-3 h-3" />
                                        )}
                                    </button>
                                </div>
                                {hashPath && (
                                    <div className="flex items-center gap-2 font-mono text-[10px]">
                                        <span className="shrink-0 w-20 text-dim">
                                            .22000
                                        </span>
                                        <span
                                            className="flex-1 truncate text-primary"
                                            title={hashPath}
                                        >
                                            {hashPath}
                                        </span>
                                        <button
                                            type="button"
                                            onClick={() => copyPath(hashPath)}
                                            className="shrink-0 p-1 rounded hover:bg-surface-2 text-muted-foreground hover:text-foreground cursor-pointer"
                                            title="Copy hash file path"
                                        >
                                            {copiedPath === hashPath ? (
                                                <Check className="w-3 h-3 text-signal-good" />
                                            ) : (
                                                <Copy className="w-3 h-3" />
                                            )}
                                        </button>
                                    </div>
                                )}
                            </div>
                        ) : (
                            <p className="font-mono text-[10px] text-dim">
                                No capture yet — press Start to begin collecting.
                                Hashcat mode-22000 hashes are extracted every few
                                seconds while running and appear in the Loot Chest
                                on the Wifite Audit tab.
                            </p>
                        )}
                    </div>

                    {/* Playbook summary */}
                    <div className="rounded-md border border-border bg-surface-0/60 p-3">
                        <div className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground mb-2">
                            Ported Playbook · jayofelony/pwnagotchi 2.9.2
                        </div>
                        <div className="grid grid-cols-1 sm:grid-cols-2 gap-x-4 gap-y-1.5 font-mono text-[10px] leading-relaxed text-muted-foreground">
                            <p className="flex items-start gap-1.5">
                                <Radio className="w-3 h-3 text-signal-warn shrink-0 mt-0.5" />
                                <span>
                                    <span className="text-foreground">
                                        Deauth:
                                    </span>{" "}
                                    disconnects clients to force a fresh 4-way
                                    handshake, sniffing it mid-exchange.
                                </span>
                            </p>
                            <p className="flex items-start gap-1.5">
                                <KeyRound className="w-3 h-3 text-primary shrink-0 mt-0.5" />
                                <span>
                                    <span className="text-foreground">
                                        Association / PMKID:
                                    </span>{" "}
                                    associates with APs so they leak a PMKID in
                                    the first EAPOL-Key message — no client
                                    needed.
                                </span>
                            </p>
                            <p className="flex items-start gap-1.5">
                                {active ? (
                                    <Wifi className="w-3 h-3 text-signal-good shrink-0 mt-0.5" />
                                ) : (
                                    <WifiOff className="w-3 h-3 text-signal-good shrink-0 mt-0.5" />
                                )}
                                <span>
                                    <span className="text-foreground">
                                        Passive capture:
                                    </span>{" "}
                                    hops channels and records any handshake that
                                    occurs, including whitelisted networks.
                                </span>
                            </p>
                            <p className="flex items-start gap-1.5">
                                <Shield className="w-3 h-3 text-primary shrink-0 mt-0.5" />
                                <span>
                                    <span className="text-foreground">
                                        Whitelist &amp; TTLs:
                                    </span>{" "}
                                    listed BSSIDs are protected via a compiled BPF
                                    filter; timing defaults mirror upstream (30s
                                    epochs, 5s min recon, 3 interactions/MAC).
                                </span>
                            </p>
                        </div>
                    </div>
                </div>
            </div>

            {error && (
                <div
                    role="alert"
                    className="lg:col-span-12 px-3.5 py-2.5 rounded-lg border border-danger/40 bg-danger/10 text-danger font-mono text-xs flex items-center gap-2.5"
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
        </div>
    );
}
