import { useEffect, useMemo, useState } from "react";
import { useNavigate } from "react-router-dom";
import {
    Search,
    ArrowUpDown,
    ArrowUp,
    ArrowDown,
    Crosshair,
    ShieldAlert,
    Radio,
    Copy,
    Check,
    Wifi,
    SlidersHorizontal,
    Play,
    Signal,
    Layers,
} from "lucide-react";
import { useBeaconCapture } from "../hooks/useBeaconCapture";
import { bandOf } from "./channelStats";
import {
    BandPill,
    SignalBars,
    formatRelativeAge,
    getSignalQuality,
} from "../components/ui/SignalMeter";
import { SecurityBadge } from "../components/spectrum/ApInspectorPanel";
import { cn } from "../components/ui/tooltip";

type SortField = "rssi" | "ssid" | "bssid" | "channel" | "timestamp_ms";
type BandFilter = "all" | "2.4" | "5" | "6";

export function Dashboard() {
    const navigate = useNavigate();
    const {
        beacons,
        isCapturing,
        isTransitioning,
        selectedInterface,
        channelLock,
        currentChannel,
        packetsPerSec,
        totalFrames,
        startCapture,
    } = useBeaconCapture();

    const [query, setQuery] = useState("");
    const [bandFilter, setBandFilter] = useState<BandFilter>("all");
    const [sortField, setSortField] = useState<SortField>("rssi");
    const [sortDir, setSortDir] = useState<"asc" | "desc">("desc");
    const [copiedBssid, setCopiedBssid] = useState<string | null>(null);
    const [now, setNow] = useState(() => Date.now());

    // Gentle 2s tick solely to keep "Last Seen" ages fresh without thrashing
    useEffect(() => {
        if (beacons.size === 0) return;
        const id = window.setInterval(() => setNow(Date.now()), 2000);
        return () => window.clearInterval(id);
    }, [beacons.size]);

    const allList = useMemo(() => Array.from(beacons.values()), [beacons]);

    const stats = useMemo(() => {
        let count24 = 0;
        let count5 = 0;
        let count6 = 0;
        let strongest: (typeof allList)[number] | null = null;
        const channelCounts = new Map<number, number>();

        for (const ap of allList) {
            const b = bandOf(ap.frequency_mhz);
            if (b === "2.4") count24++;
            else if (b === "5") count5++;
            else if (b === "6") count6++;

            if (!strongest || ap.rssi > strongest.rssi) {
                strongest = ap;
            }
            if (ap.channel > 0) {
                channelCounts.set(ap.channel, (channelCounts.get(ap.channel) ?? 0) + 1);
            }
        }

        let busiestChannel = 0;
        let busiestCount = 0;
        for (const [ch, cnt] of channelCounts.entries()) {
            if (cnt > busiestCount) {
                busiestChannel = ch;
                busiestCount = cnt;
            }
        }

        return {
            total: allList.length,
            count24,
            count5,
            count6,
            strongest,
            busiestChannel,
            busiestCount,
        };
    }, [allList]);

    const filteredAndSorted = useMemo(() => {
        const q = query.trim().toLowerCase();

        const filtered = allList.filter((ap) => {
            if (bandFilter !== "all" && bandOf(ap.frequency_mhz) !== bandFilter) {
                return false;
            }
            if (!q) return true;
            return (
                ap.ssid.toLowerCase().includes(q) ||
                ap.bssid.toLowerCase().includes(q) ||
                String(ap.channel) === q
            );
        });

        const dir = sortDir === "asc" ? 1 : -1;
        return filtered.sort((a, b) => {
            switch (sortField) {
                case "ssid":
                    return (a.ssid || "\uffff").localeCompare(b.ssid || "\uffff") * dir;
                case "bssid":
                    return a.bssid.localeCompare(b.bssid) * dir;
                case "channel":
                    return (a.channel - b.channel) * dir;
                case "timestamp_ms":
                    return (a.timestamp_ms - b.timestamp_ms) * dir;
                case "rssi":
                default:
                    return (a.rssi - b.rssi) * dir;
            }
        });
    }, [allList, bandFilter, query, sortField, sortDir]);

    const handleSort = (field: SortField) => {
        if (sortField === field) {
            setSortDir((prev) => (prev === "desc" ? "asc" : "desc"));
        } else {
            setSortField(field);
            setSortDir(field === "ssid" || field === "bssid" || field === "channel" ? "asc" : "desc");
        }
    };

    const handleCopyBssid = (bssid: string) => {
        navigator.clipboard.writeText(bssid).then(() => {
            setCopiedBssid(bssid);
            window.setTimeout(() => setCopiedBssid((curr) => (curr === bssid ? null : curr)), 1500);
        });
    };

    const renderSortIcon = (field: SortField) => {
        if (sortField !== field) {
            return <ArrowUpDown className="w-3 h-3 text-dim" />;
        }
        return sortDir === "asc" ? (
            <ArrowUp className="w-3 h-3 text-primary" />
        ) : (
            <ArrowDown className="w-3 h-3 text-primary" />
        );
    };

    const congestionLabel =
        stats.busiestCount >= 8 ? "High" : stats.busiestCount >= 4 ? "Moderate" : stats.total > 0 ? "Low" : "Idle";
    const congestionColor =
        stats.busiestCount >= 8
            ? "text-danger bg-danger/12 border-danger/30"
            : stats.busiestCount >= 4
                ? "text-signal-warn bg-signal-warn/12 border-signal-warn/30"
                : "text-signal-good bg-signal-good/12 border-signal-good/30";

    return (
        <div className="h-full min-h-0 flex flex-col gap-4">
            {/* Page Heading */}
            <div className="flex flex-wrap items-end justify-between gap-2">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground">
                        Network Reconnaissance
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        Live 802.11 beacon inventory on{" "}
                        <span className="font-mono text-foreground">{selectedInterface}</span>
                        {isCapturing && currentChannel > 0 && (
                            <>
                                {" "}· tuned to{" "}
                                <span className="font-mono text-primary">
                                    CH {currentChannel}
                                </span>
                                {channelLock ? " (locked)" : " (hopping)"}
                            </>
                        )}
                    </p>
                </div>
            </div>

            {/* Asymmetric Bento Telemetry Strip */}
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-12 gap-3 shrink-0">
                {/* Discovered APs + Band Split (wider card) */}
                <div className="panel p-4 lg:col-span-4 flex flex-col justify-between gap-3">
                    <div className="flex items-center justify-between">
                        <span className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                            Visible Access Points
                        </span>
                        <Wifi className="w-4 h-4 text-primary" />
                    </div>
                    <div className="flex items-baseline justify-between gap-3">
                        <span className="font-mono text-3xl font-bold text-foreground num-tabular">
                            {stats.total}
                        </span>
                        <div className="flex items-center gap-2 font-mono text-[11px] num-tabular">
                            <span className="text-band-24">2.4G: {stats.count24}</span>
                            <span className="text-dim">·</span>
                            <span className="text-band-5">5G: {stats.count5}</span>
                            {stats.count6 > 0 && (
                                <>
                                    <span className="text-dim">·</span>
                                    <span className="text-band-6">6G: {stats.count6}</span>
                                </>
                            )}
                        </div>
                    </div>
                    {/* Segmented Band Ratio Bar */}
                    <div className="h-1.5 w-full rounded-full bg-surface-0 overflow-hidden flex gap-px">
                        {stats.total > 0 ? (
                            <>
                                {stats.count24 > 0 && (
                                    <div
                                        className="bg-band-24 h-full transition-all"
                                        style={{ width: `${(stats.count24 / stats.total) * 100}%` }}
                                    />
                                )}
                                {stats.count5 > 0 && (
                                    <div
                                        className="bg-band-5 h-full transition-all"
                                        style={{ width: `${(stats.count5 / stats.total) * 100}%` }}
                                    />
                                )}
                                {stats.count6 > 0 && (
                                    <div
                                        className="bg-band-6 h-full transition-all"
                                        style={{ width: `${(stats.count6 / stats.total) * 100}%` }}
                                    />
                                )}
                            </>
                        ) : (
                            <div className="w-full h-full bg-surface-3/60" />
                        )}
                    </div>
                </div>

                {/* Strongest Signal */}
                <div className="panel p-4 lg:col-span-3 flex flex-col justify-between gap-2">
                    <div className="flex items-center justify-between">
                        <span className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                            Strongest Signal
                        </span>
                        <Signal className="w-4 h-4 text-signal-good" />
                    </div>
                    <div className="flex items-baseline gap-2">
                        <span
                            className={cn(
                                "font-mono text-2xl font-bold num-tabular",
                                stats.strongest ? getSignalQuality(stats.strongest.rssi).textClass : "text-dim"
                            )}
                        >
                            {stats.strongest ? `${stats.strongest.rssi}` : "--"}
                        </span>
                        <span className="font-mono text-xs text-muted-foreground">dBm</span>
                    </div>
                    <div className="font-mono text-[11px] text-muted-foreground truncate">
                        {stats.strongest
                            ? `${stats.strongest.ssid || "<hidden>"} · CH ${stats.strongest.channel}`
                            : "No beacons received"}
                    </div>
                </div>

                {/* Busiest Channel */}
                <div className="panel p-4 lg:col-span-3 flex flex-col justify-between gap-2">
                    <div className="flex items-center justify-between">
                        <span className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                            Peak Congestion
                        </span>
                        <Layers className="w-4 h-4 text-signal-warn" />
                    </div>
                    <div className="flex items-center justify-between gap-2">
                        <span className="font-mono text-2xl font-bold text-foreground num-tabular">
                            {stats.busiestChannel > 0 ? `CH ${stats.busiestChannel}` : "--"}
                        </span>
                        <span
                            className={cn(
                                "text-[10px] font-mono uppercase tracking-wider px-2 py-0.5 rounded border",
                                congestionColor
                            )}
                        >
                            {congestionLabel}
                        </span>
                    </div>
                    <div className="font-mono text-[11px] text-muted-foreground">
                        {stats.busiestChannel > 0
                            ? `${stats.busiestCount} AP${stats.busiestCount === 1 ? "" : "s"} sharing channel`
                            : "Waiting for scan data"}
                    </div>
                </div>

                {/* Packet Throughput */}
                <div className="panel p-4 lg:col-span-2 flex flex-col justify-between gap-2">
                    <div className="flex items-center justify-between">
                        <span className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                            Frame Rate
                        </span>
                        <Radio className={cn("w-4 h-4", isCapturing ? "text-primary" : "text-dim")} />
                    </div>
                    <div className="flex items-baseline gap-1.5">
                        <span className="font-mono text-2xl font-bold text-foreground num-tabular">
                            {packetsPerSec}
                        </span>
                        <span className="font-mono text-xs text-muted-foreground">pkt/s</span>
                    </div>
                    <div className="font-mono text-[11px] text-muted-foreground num-tabular">
                        {totalFrames.toLocaleString()} total frames
                    </div>
                </div>
            </div>

            {/* Main Access Point Table Panel */}
            <div className="panel flex-1 min-h-0 flex flex-col overflow-hidden">
                {/* Table Controls */}
                <div className="px-4 py-3 border-b border-border flex flex-wrap items-center justify-between gap-3 bg-surface-1">
                    {/* Search */}
                    <div className="relative flex-1 min-w-[200px] max-w-sm">
                        <Search className="w-3.5 h-3.5 text-dim absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
                        <input
                            type="text"
                            value={query}
                            onChange={(e) => setQuery(e.target.value)}
                            placeholder="Filter SSID, BSSID, or channel…"
                            className="instrument-input w-full h-8 pl-8 pr-3 text-xs font-mono placeholder:text-dim"
                        />
                    </div>

                    {/* Band Segmented Filter */}
                    <div className="flex items-center gap-1 bg-surface-0 p-1 rounded-md border border-border">
                        {(
                            [
                                { id: "all", label: "All", count: stats.total },
                                { id: "2.4", label: "2.4G", count: stats.count24 },
                                { id: "5", label: "5G", count: stats.count5 },
                                { id: "6", label: "6G", count: stats.count6 },
                            ] as const
                        ).map((tab) => (
                            <button
                                key={tab.id}
                                type="button"
                                onClick={() => setBandFilter(tab.id)}
                                className={cn(
                                    "px-2.5 py-1 rounded text-[11px] font-mono transition-colors cursor-pointer flex items-center gap-1.5",
                                    bandFilter === tab.id
                                        ? "bg-surface-2 text-foreground font-semibold border border-border-strong"
                                        : "text-muted-foreground hover:text-foreground border border-transparent"
                                )}
                            >
                                <span>{tab.label}</span>
                                <span className="text-[10px] text-dim num-tabular">{tab.count}</span>
                            </button>
                        ))}
                    </div>
                </div>

                {/* Scrollable Data Table */}
                <div className="flex-1 min-h-0 overflow-auto">
                    {filteredAndSorted.length === 0 ? (
                        <div className="h-full min-h-[260px] flex flex-col items-center justify-center p-8 text-center">
                            <div className="w-12 h-12 rounded-xl bg-surface-2 border border-border flex items-center justify-center mb-3">
                                <Radio
                                    className={cn(
                                        "w-5 h-5",
                                        isCapturing ? "text-primary live-dot" : "text-muted-foreground"
                                    )}
                                />
                            </div>
                            <h3 className="font-display text-sm font-semibold text-foreground">
                                {allList.length > 0
                                    ? "No networks match your filter"
                                    : isCapturing
                                        ? `Listening for beacons on ${selectedInterface}…`
                                        : "Sniffer is standing by"}
                            </h3>
                            <p className="text-xs text-muted-foreground max-w-sm mt-1">
                                {allList.length > 0
                                    ? "Try clearing the search query or switching the band filter."
                                    : isCapturing
                                        ? "Hopping across wireless channels. Nearby access points will appear as beacons arrive."
                                        : "Start a live capture using the top bar or button below to populate nearby WiFi networks."}
                            </p>
                            {allList.length === 0 && !isCapturing && (
                                <div className="flex items-center gap-2.5 mt-4">
                                    <button
                                        type="button"
                                        disabled={isTransitioning}
                                        onClick={() => void startCapture(selectedInterface)}
                                        className="h-9 px-4 rounded-md bg-primary text-primary-foreground font-semibold text-xs hover:bg-primary-hover transition-colors inline-flex items-center gap-2 cursor-pointer disabled:opacity-50"
                                    >
                                        <Play className="w-3.5 h-3.5 fill-current" />
                                        Start Capture ({selectedInterface})
                                    </button>
                                    <button
                                        type="button"
                                        onClick={() => navigate("/settings")}
                                        className="h-9 px-3.5 rounded-md bg-surface-2 hover:bg-surface-3 border border-border text-foreground text-xs transition-colors inline-flex items-center gap-1.5 cursor-pointer"
                                    >
                                        <SlidersHorizontal className="w-3.5 h-3.5" />
                                        Adapters
                                    </button>
                                </div>
                            )}
                        </div>
                    ) : (
                        <table className="w-full text-left border-collapse">
                            <thead className="sticky top-0 z-10 bg-surface-2 border-b border-border">
                                <tr className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground">
                                    <th className="py-2.5 px-4 font-medium">
                                        <button
                                            type="button"
                                            onClick={() => handleSort("ssid")}
                                            className="inline-flex items-center gap-1.5 hover:text-foreground cursor-pointer"
                                        >
                                            SSID {renderSortIcon("ssid")}
                                        </button>
                                    </th>
                                    <th className="py-2.5 px-4 font-medium">
                                        <button
                                            type="button"
                                            onClick={() => handleSort("bssid")}
                                            className="inline-flex items-center gap-1.5 hover:text-foreground cursor-pointer"
                                        >
                                            BSSID {renderSortIcon("bssid")}
                                        </button>
                                    </th>
                                    <th className="py-2.5 px-4 font-medium">
                                        <button
                                            type="button"
                                            onClick={() => handleSort("channel")}
                                            className="inline-flex items-center gap-1.5 hover:text-foreground cursor-pointer"
                                        >
                                            Channel {renderSortIcon("channel")}
                                        </button>
                                    </th>
                                    <th className="py-2.5 px-4 font-medium text-right">
                                        <button
                                            type="button"
                                            onClick={() => handleSort("rssi")}
                                            className="inline-flex items-center gap-1.5 hover:text-foreground cursor-pointer ml-auto"
                                        >
                                            Signal {renderSortIcon("rssi")}
                                        </button>
                                    </th>
                                    <th className="py-2.5 px-4 font-medium text-right hidden md:table-cell">
                                        <button
                                            type="button"
                                            onClick={() => handleSort("timestamp_ms")}
                                            className="inline-flex items-center gap-1.5 hover:text-foreground cursor-pointer ml-auto"
                                        >
                                            Seen {renderSortIcon("timestamp_ms")}
                                        </button>
                                    </th>
                                    <th className="py-2.5 px-4 font-medium text-right">Actions</th>
                                </tr>
                            </thead>
                            <tbody className="divide-y divide-border/60 text-xs">
                                {filteredAndSorted.map((ap) => {
                                    const quality = getSignalQuality(ap.rssi);
                                    const ageMs = now - ap.timestamp_ms;
                                    const isStale = ageMs > 30000;

                                    return (
                                        <tr
                                            key={ap.bssid}
                                            className={cn(
                                                "hover:bg-surface-2/70 transition-colors group",
                                                isStale && "opacity-60"
                                            )}
                                        >
                                            {/* SSID */}
                                            <td className="py-2.5 px-4 max-w-[260px]">
                                                <div className="flex items-center gap-2 min-w-0">
                                                    {ap.ssid ? (
                                                        <span className="font-medium text-foreground truncate" title={ap.ssid}>
                                                            {ap.ssid}
                                                        </span>
                                                    ) : (
                                                        <span className="font-mono text-[11px] text-dim italic">
                                                            &lt;hidden network&gt;
                                                        </span>
                                                    )}
                                                    {ap.security && <SecurityBadge security={ap.security} />}
                                                </div>
                                            </td>

                                            {/* BSSID */}
                                            <td className="py-2.5 px-4 font-mono text-muted-foreground num-tabular whitespace-nowrap">
                                                <div className="inline-flex items-center gap-1.5">
                                                    <span className="group-hover:text-foreground transition-colors">
                                                        {ap.bssid}
                                                    </span>
                                                    <button
                                                        type="button"
                                                        onClick={() => handleCopyBssid(ap.bssid)}
                                                        title="Copy BSSID"
                                                        className="opacity-0 group-hover:opacity-100 p-1 rounded hover:bg-surface-3 text-muted-foreground hover:text-foreground transition-opacity cursor-pointer"
                                                    >
                                                        {copiedBssid === ap.bssid ? (
                                                            <Check className="w-3 h-3 text-signal-good" />
                                                        ) : (
                                                            <Copy className="w-3 h-3" />
                                                        )}
                                                    </button>
                                                </div>
                                            </td>

                                            {/* Band & Channel */}
                                            <td className="py-2.5 px-4 whitespace-nowrap">
                                                <div className="inline-flex items-center gap-2 font-mono num-tabular">
                                                    <BandPill frequencyMhz={ap.frequency_mhz} />
                                                    <span className="text-foreground font-medium">
                                                        CH {ap.channel || "—"}
                                                    </span>
                                                    {ap.channel_width_mhz && ap.channel_width_mhz > 20 && (
                                                        <span className="text-[10px] text-primary">
                                                            {ap.channel_width_mhz}M
                                                        </span>
                                                    )}
                                                    {ap.frequency_mhz > 0 && (
                                                        <span className="text-[11px] text-dim hidden lg:inline">
                                                            {ap.frequency_mhz} MHz
                                                        </span>
                                                    )}
                                                </div>
                                            </td>

                                            {/* Signal Strength */}
                                            <td className="py-2.5 px-4 text-right whitespace-nowrap">
                                                <div className="inline-flex items-center justify-end gap-2.5">
                                                    <SignalBars rssi={ap.rssi} />
                                                    <div className="w-14 h-1.5 rounded-full bg-surface-0 overflow-hidden hidden sm:block">
                                                        <div
                                                            className={cn("h-full rounded-full", quality.barClass)}
                                                            style={{ width: `${quality.percent}%` }}
                                                        />
                                                    </div>
                                                    <span
                                                        className={cn(
                                                            "font-mono font-semibold num-tabular w-12 text-right",
                                                            quality.textClass
                                                        )}
                                                    >
                                                        {ap.rssi}
                                                        <span className="text-[10px] font-normal text-dim ml-0.5">
                                                            dBm
                                                        </span>
                                                    </span>
                                                </div>
                                            </td>

                                            {/* Last Seen */}
                                            <td className="py-2.5 px-4 text-right font-mono text-[11px] text-muted-foreground num-tabular hidden md:table-cell whitespace-nowrap">
                                                {formatRelativeAge(ap.timestamp_ms, now)}
                                            </td>

                                            {/* Quick Actions */}
                                            <td className="py-2.5 px-4 text-right whitespace-nowrap">
                                                <div className="inline-flex items-center gap-1.5">
                                                    <button
                                                        type="button"
                                                        onClick={() =>
                                                            navigate(
                                                                `/hunt?bssid=${encodeURIComponent(ap.bssid)}&ch=${ap.channel}`
                                                            )
                                                        }
                                                        title={`Track ${ap.ssid || ap.bssid} in Hunt Mode`}
                                                        className="px-2 py-1 rounded text-[11px] font-mono bg-surface-2 hover:bg-danger/15 text-muted-foreground hover:text-danger border border-border hover:border-danger/40 transition-colors inline-flex items-center gap-1 cursor-pointer"
                                                    >
                                                        <Crosshair className="w-3 h-3" />
                                                        Hunt
                                                    </button>
                                                    <button
                                                        type="button"
                                                        onClick={() =>
                                                            navigate(
                                                                `/audit?bssid=${encodeURIComponent(ap.bssid)}&ch=${ap.channel}`
                                                            )
                                                        }
                                                        title={`Open ${ap.ssid || ap.bssid} in Audit Suite`}
                                                        className="px-2 py-1 rounded text-[11px] font-mono bg-surface-2 hover:bg-signal-warn/15 text-muted-foreground hover:text-signal-warn border border-border hover:border-signal-warn/40 transition-colors inline-flex items-center gap-1 cursor-pointer"
                                                    >
                                                        <ShieldAlert className="w-3 h-3" />
                                                        Audit
                                                    </button>
                                                </div>
                                            </td>
                                        </tr>
                                    );
                                })}
                            </tbody>
                        </table>
                    )}
                </div>
            </div>
        </div>
    );
}
