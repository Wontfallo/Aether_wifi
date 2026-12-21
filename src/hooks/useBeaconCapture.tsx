/**
 * Aether — useBeaconCapture Hook & Raw RF Telemetry Context
 *
 * Manages live packet capture, batched raw 802.11 RF spectrum bins, enriched
 * beacon metadata, per-AP RSSI history, channel locking, and interface discovery.
 */

import {
    useCallback,
    useEffect,
    useMemo,
    useRef,
    useState,
    createContext,
    useContext,
    type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
    formatTauriError,
    isTauriRuntime,
    type BeaconBatch,
    type BeaconFrame,
    type CaptureStatus,
    type CaptureStoppedEvent,
    type EnvironmentInfo,
    type NetworkInterface,
    type SpectrumBin,
} from "../types/capture";

const MAX_STREAM_LENGTH = 3000;
const MAX_AP_SPARKLINE_POINTS = 32;
const BIN_DECAY_TTL_MS = 3500;

export interface TimedSpectrumBin extends SpectrumBin {
    lastSeenMs: number;
}

export interface FrameBreakdown {
    mgmt: number;
    data: number;
    ctrl: number;
}

export interface UseBeaconCaptureResult {
    /** Map of BSSID -> latest enriched BeaconFrame */
    beacons: Map<string, BeaconFrame>;
    /** Rolling chronological stream of beacon samples (for Hunt mode) */
    beaconStream: BeaconFrame[];
    /** Per-BSSID rolling RSSI history (last ~32 samples) for AP Inspector sparklines */
    apRssiHistory: Map<string, number[]>;
    /** Latest raw 802.11 per-frequency spectrum bins (with short TTL persistence across hops) */
    spectrumBins: TimedSpectrumBin[];
    /** Monotonic sweep counter incremented on every 250ms batch to drive the Waterfall canvas */
    spectrumSweepId: number;
    /** Whether packet capture is currently active */
    isCapturing: boolean;
    /** True while start/stop IPC is in flight */
    isTransitioning: boolean;
    /** Currently active or selected wireless interface */
    selectedInterface: string;
    /** Change the selected interface */
    setSelectedInterface: (iface: string) => void;
    /** Discovered system network interfaces */
    interfaces: NetworkInterface[];
    /** True while refreshing interface list */
    isRefreshingInterfaces: boolean;
    /** Refresh interfaces from Rust backend */
    refreshInterfaces: () => Promise<NetworkInterface[]>;
    /** Host environment details (WSL2, root, tools) */
    envInfo: EnvironmentInfo | null;
    /** Locked channel number, or null when Auto-Hop is active */
    channelLock: number | null;
    /** Current radio channel reported by hopper/lock (0 if unknown) */
    currentChannel: number;
    /** Lock to a channel number, or pass null for Auto-Hop */
    setChannelLock: (channel: number | null) => Promise<void>;
    /** Beacons/sec over most recent batch window */
    packetsPerSec: number;
    /** ALL raw 802.11 frames/sec (mgmt + data + ctrl) over most recent batch window */
    rawPacketsPerSec: number;
    /** Raw captured bytes/sec over most recent batch window */
    rawBytesPerSec: number;
    /** Frame type counts in the latest sweep */
    frameBreakdown: FrameBreakdown;
    /** Cumulative beacons parsed in this session */
    totalFrames: number;
    /** Cumulative raw 802.11 packets parsed in this session */
    totalRawPackets: number;
    /** Error message from the last failed operation, or null */
    error: string | null;
    /** Dismiss the current error message */
    clearError: () => void;
    /** Clear accumulated beacons, spectrum bins, and history */
    clearBeacons: () => void;
    /** Start capturing on the given (or currently selected) interface */
    startCapture: (interfaceName?: string) => Promise<void>;
    /** Stop the active capture session */
    stopCapture: () => Promise<void>;
}

const BeaconCaptureContext = createContext<UseBeaconCaptureResult | null>(null);

function pickBestInterface(
    ifaces: NetworkInterface[],
    envDefault: string | null | undefined,
    currentSelection: string
): string {
    const names = new Set(ifaces.map((i) => i.name));
    if (currentSelection && names.has(currentSelection)) {
        return currentSelection;
    }
    if (envDefault && names.has(envDefault)) {
        return envDefault;
    }
    const wireless = ifaces.filter((i) => i.is_wireless);
    const monitor = wireless.find((i) => i.mode === "monitor");
    if (monitor) return monitor.name;
    if (wireless.length > 0) return wireless[0].name;
    if (envDefault) return envDefault;
    return currentSelection || "wlan0";
}

export function BeaconCaptureProvider({ children }: { children: ReactNode }) {
    const [beacons, setBeacons] = useState<Map<string, BeaconFrame>>(() => new Map());
    const [beaconStream, setBeaconStream] = useState<BeaconFrame[]>([]);
    const [apRssiHistory, setApRssiHistory] = useState<Map<string, number[]>>(() => new Map());
    const [spectrumBins, setSpectrumBins] = useState<TimedSpectrumBin[]>([]);
    const [spectrumSweepId, setSpectrumSweepId] = useState(0);

    const [isCapturing, setIsCapturing] = useState(false);
    const [isTransitioning, setIsTransitioning] = useState(false);
    const [selectedInterface, setSelectedInterfaceState] = useState("wlan0");
    const [interfaces, setInterfaces] = useState<NetworkInterface[]>([]);
    const [isRefreshingInterfaces, setIsRefreshingInterfaces] = useState(false);
    const [envInfo, setEnvInfo] = useState<EnvironmentInfo | null>(null);
    const [channelLock, setChannelLockState] = useState<number | null>(null);
    const [currentChannel, setCurrentChannel] = useState<number>(0);

    const [packetsPerSec, setPacketsPerSec] = useState<number>(0);
    const [rawPacketsPerSec, setRawPacketsPerSec] = useState<number>(0);
    const [rawBytesPerSec, setRawBytesPerSec] = useState<number>(0);
    const [frameBreakdown, setFrameBreakdown] = useState<FrameBreakdown>({
        mgmt: 0,
        data: 0,
        ctrl: 0,
    });
    const [totalFrames, setTotalFrames] = useState<number>(0);
    const [totalRawPackets, setTotalRawPackets] = useState<number>(0);
    const [error, setError] = useState<string | null>(null);

    const beaconsRef = useRef<Map<string, BeaconFrame>>(new Map());
    const streamRef = useRef<BeaconFrame[]>([]);
    const historyRef = useRef<Map<string, number[]>>(new Map());
    const binsMapRef = useRef<Map<number, TimedSpectrumBin>>(new Map());
    const selectedInterfaceRef = useRef(selectedInterface);
    const channelLockRef = useRef<number | null>(channelLock);
    const totalFramesRef = useRef<number>(0);
    const totalRawRef = useRef<number>(0);

    selectedInterfaceRef.current = selectedInterface;
    channelLockRef.current = channelLock;

    const setSelectedInterface = useCallback((iface: string) => {
        setSelectedInterfaceState(iface);
    }, []);

    const clearError = useCallback(() => setError(null), []);

    const clearBeacons = useCallback(() => {
        beaconsRef.current = new Map();
        streamRef.current = [];
        historyRef.current = new Map();
        binsMapRef.current = new Map();
        totalFramesRef.current = 0;
        totalRawRef.current = 0;
        setBeacons(new Map());
        setBeaconStream([]);
        setApRssiHistory(new Map());
        setSpectrumBins([]);
        setTotalFrames(0);
        setTotalRawPackets(0);
        setPacketsPerSec(0);
        setRawPacketsPerSec(0);
        setRawBytesPerSec(0);
        setFrameBreakdown({ mgmt: 0, data: 0, ctrl: 0 });
    }, []);

    const ingestBatch = useCallback((batch: BeaconBatch) => {
        const now = Date.now();
        const winMs = Math.max(batch.window_ms || 250, 100);

        if (batch.latest.length > 0) {
            for (const beacon of batch.latest) {
                beaconsRef.current.set(beacon.bssid, beacon);
                const hist = historyRef.current.get(beacon.bssid) ?? [];
                const nextHist =
                    hist.length >= MAX_AP_SPARKLINE_POINTS
                        ? [...hist.slice(1), beacon.rssi]
                        : [...hist, beacon.rssi];
                historyRef.current.set(beacon.bssid, nextHist);
            }
            setBeacons(new Map(beaconsRef.current));
            setApRssiHistory(new Map(historyRef.current));
        }

        if (batch.samples.length > 0) {
            const nextStream = streamRef.current;
            for (const sample of batch.samples) {
                nextStream.push(sample);
            }
            if (nextStream.length > MAX_STREAM_LENGTH) {
                streamRef.current = nextStream.slice(-MAX_STREAM_LENGTH);
            }
            setBeaconStream([...streamRef.current]);
        }

        // Update raw RF spectrum bins (decay old bins gracefully over 3.5s while hopping)
        let mgmt = 0;
        let data = 0;
        let ctrl = 0;
        if (batch.spectrum_bins && batch.spectrum_bins.length > 0) {
            for (const bin of batch.spectrum_bins) {
                mgmt += bin.mgmt_count;
                data += bin.data_count;
                ctrl += bin.ctrl_count;
                binsMapRef.current.set(bin.frequency_mhz, {
                    ...bin,
                    lastSeenMs: now,
                });
            }
        }
        // Prune expired frequency bins
        for (const [freq, entry] of binsMapRef.current.entries()) {
            if (now - entry.lastSeenMs > BIN_DECAY_TTL_MS) {
                binsMapRef.current.delete(freq);
            }
        }
        setSpectrumBins(Array.from(binsMapRef.current.values()));
        setSpectrumSweepId((id) => id + 1);
        setFrameBreakdown({ mgmt, data, ctrl });

        if (batch.frame_count > 0) {
            totalFramesRef.current += batch.frame_count;
            setTotalFrames(totalFramesRef.current);
            setPacketsPerSec(Math.round((batch.frame_count * 1000) / winMs));
        } else {
            setPacketsPerSec(0);
        }

        const rawCount = batch.raw_packet_count ?? batch.frame_count;
        const rawBytes = batch.raw_bytes ?? 0;
        if (rawCount > 0) {
            totalRawRef.current += rawCount;
            setTotalRawPackets(totalRawRef.current);
            setRawPacketsPerSec(Math.round((rawCount * 1000) / winMs));
            setRawBytesPerSec(Math.round((rawBytes * 1000) / winMs));
        } else {
            setRawPacketsPerSec(0);
            setRawBytesPerSec(0);
        }

        if (batch.current_channel > 0) {
            setCurrentChannel(batch.current_channel);
        }
        setChannelLockState(batch.channel_lock ?? null);
    }, []);

    const refreshInterfaces = useCallback(async (): Promise<NetworkInterface[]> => {
        if (!isTauriRuntime()) return [];
        setIsRefreshingInterfaces(true);
        try {
            const list = await invoke<NetworkInterface[]>("list_interfaces");
            setInterfaces(list);
            setSelectedInterfaceState((prev) =>
                pickBestInterface(list, envInfo?.default_interface, prev)
            );
            return list;
        } catch (err: unknown) {
            setError(formatTauriError(err));
            return [];
        } finally {
            setIsRefreshingInterfaces(false);
        }
    }, [envInfo?.default_interface]);

    // Sync backend capture status, environment info, and interfaces on initial mount
    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;

        async function bootstrap() {
            const [envRes, statusRes, ifacesRes] = await Promise.allSettled([
                invoke<EnvironmentInfo>("get_environment_info"),
                invoke<CaptureStatus>("capture_status"),
                invoke<NetworkInterface[]>("list_interfaces"),
            ]);

            if (cancelled) return;

            const env = envRes.status === "fulfilled" ? envRes.value : null;
            if (env) setEnvInfo(env);

            const status = statusRes.status === "fulfilled" ? statusRes.value : null;
            const ifaceList = ifacesRes.status === "fulfilled" ? ifacesRes.value : [];
            if (ifacesRes.status === "fulfilled") {
                setInterfaces(ifaceList);
            }

            if (status && status.active) {
                setIsCapturing(true);
                if (status.interface_name) {
                    setSelectedInterfaceState(status.interface_name);
                }
                setChannelLockState(status.channel_lock ?? null);
                setCurrentChannel(status.current_channel ?? 0);
            } else {
                setSelectedInterfaceState((prev) =>
                    pickBestInterface(ifaceList, env?.default_interface, prev)
                );
            }
        }

        void bootstrap();
        return () => {
            cancelled = true;
        };
    }, []);

    // Register persistent, leak-proof Tauri event listeners once for the provider lifetime
    useEffect(() => {
        if (!isTauriRuntime()) {
            // Optional standalone-browser preview mode (`?demo=1`) — strictly inactive in Tauri
            const isDemo =
                typeof window !== "undefined" &&
                new URLSearchParams(window.location.search).get("demo") === "1";
            if (!isDemo) return;

            setIsCapturing(true);
            let tick = 0;
            const emitDemoSweep = () => {
                tick += 1;
                const now = Date.now();
                const jitter = (seed: number, amp = 2) =>
                    Math.round(Math.sin(tick * 0.7 + seed) * amp);

                const aps: BeaconFrame[] = [
                    {
                        bssid: "74:AC:B9:4E:12:01",
                        ssid: "UniFi-Lab-2G",
                        channel: 1,
                        center_channel: 1,
                        channel_width_mhz: 20,
                        rssi: -46 + jitter(1, 2),
                        frequency_mhz: 2412,
                        timestamp_ms: now,
                        security: "WPA2/WPA3",
                        wifi_standard: "Wi-Fi 6",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 140 + tick * 12,
                        total_bytes: 98_400 + tick * 8400,
                        client_count: 3,
                        clients: ["A4:5E:60:11:22:33", "00:1B:21:44:55:66", "02:AA:BB:CC:DD:01"],
                    },
                    {
                        bssid: "50:C7:BF:88:21:06",
                        ssid: "HomeMesh-Core",
                        channel: 6,
                        center_channel: 6,
                        channel_width_mhz: 40,
                        rssi: -52 + jitter(2, 3),
                        frequency_mhz: 2437,
                        timestamp_ms: now,
                        security: "WPA3",
                        wifi_standard: "Wi-Fi 6",
                        noise_dbm: -95,
                        beacon_interval_ms: 102,
                        data_frames: 420 + tick * 28,
                        total_bytes: 412_000 + tick * 21_000,
                        client_count: 4,
                        clients: ["DC:A9:04:77:88:99", "3C:5A:B4:12:34:56", "24:0A:C4:90:10:20", "02:9F:33:11:00:44"],
                    },
                    {
                        bssid: "3C:37:86:91:AA:06",
                        ssid: "NeighborNet_6",
                        channel: 6,
                        center_channel: 6,
                        channel_width_mhz: 20,
                        rssi: -68 + jitter(3, 2),
                        frequency_mhz: 2437,
                        timestamp_ms: now,
                        security: "WPA2",
                        wifi_standard: "Wi-Fi 4",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 32 + tick * 2,
                        total_bytes: 18_200 + tick * 900,
                        client_count: 1,
                        clients: ["60:03:08:55:44:33"],
                    },
                    {
                        bssid: "04:92:26:33:BB:11",
                        ssid: "Studio-Guest",
                        channel: 11,
                        center_channel: 11,
                        channel_width_mhz: 20,
                        rssi: -58 + jitter(4, 2),
                        frequency_mhz: 2462,
                        timestamp_ms: now,
                        security: "Open",
                        wifi_standard: "Wi-Fi 5",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 95 + tick * 8,
                        total_bytes: 64_500 + tick * 5200,
                        client_count: 2,
                        clients: ["B8:27:EB:10:20:30", "02:34:56:78:9A:BC"],
                    },
                    {
                        bssid: "24:0A:C4:77:01:03",
                        ssid: "IoT-Sensors",
                        channel: 3,
                        center_channel: 3,
                        channel_width_mhz: 20,
                        rssi: -76 + jitter(5, 2),
                        frequency_mhz: 2422,
                        timestamp_ms: now,
                        security: "WPA2",
                        wifi_standard: "Wi-Fi 4",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 18 + tick,
                        total_bytes: 4200 + tick * 256,
                        client_count: 1,
                        clients: ["30:AE:A4:01:02:03"],
                    },
                    {
                        bssid: "74:AC:B9:4E:12:36",
                        ssid: "UniFi-Lab-5G",
                        channel: 36,
                        center_channel: 42,
                        channel_width_mhz: 80,
                        rssi: -43 + jitter(6, 2),
                        frequency_mhz: 5180,
                        timestamp_ms: now,
                        security: "WPA3",
                        wifi_standard: "Wi-Fi 6",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 890 + tick * 45,
                        total_bytes: 1_240_000 + tick * 48_000,
                        client_count: 3,
                        clients: ["A4:5E:60:11:22:33", "78:31:C1:44:22:11", "00:1B:21:44:55:66"],
                    },
                    {
                        bssid: "50:C7:BF:88:21:95",
                        ssid: "HomeMesh-5G",
                        channel: 149,
                        center_channel: 155,
                        channel_width_mhz: 80,
                        rssi: -56 + jitter(7, 2),
                        frequency_mhz: 5745,
                        timestamp_ms: now,
                        security: "WPA2/WPA3",
                        wifi_standard: "Wi-Fi 6",
                        noise_dbm: -96,
                        beacon_interval_ms: 102,
                        data_frames: 240 + tick * 15,
                        total_bytes: 310_000 + tick * 14_000,
                        client_count: 2,
                        clients: ["DC:A9:04:77:88:99", "02:AA:BB:CC:DD:02"],
                    },
                ];

                const burstCh6 = tick % 4 === 0 ? 4 : 0;
                const bins: SpectrumBin[] = [
                    { frequency_mhz: 2412, channel: 1, peak_dbm: -45 + jitter(1, 2), avg_dbm: -49, noise_dbm: -96, packet_count: 26, mgmt_count: 8, data_count: 14, ctrl_count: 4, bytes: 11200 },
                    { frequency_mhz: 2422, channel: 3, peak_dbm: -75 + jitter(5, 2), avg_dbm: -78, noise_dbm: -96, packet_count: 5, mgmt_count: 3, data_count: 1, ctrl_count: 1, bytes: 640 },
                    { frequency_mhz: 2437, channel: 6, peak_dbm: -49 + burstCh6 + jitter(2, 2), avg_dbm: -55, noise_dbm: -95, packet_count: 58 + burstCh6 * 8, mgmt_count: 12, data_count: 38 + burstCh6 * 6, ctrl_count: 8, bytes: 32400 + burstCh6 * 4000 },
                    { frequency_mhz: 2462, channel: 11, peak_dbm: -57 + jitter(4, 2), avg_dbm: -61, noise_dbm: -96, packet_count: 18, mgmt_count: 6, data_count: 9, ctrl_count: 3, bytes: 6800 },
                    { frequency_mhz: 5180, channel: 36, peak_dbm: -42 + jitter(6, 2), avg_dbm: -46, noise_dbm: -96, packet_count: 72, mgmt_count: 9, data_count: 54, ctrl_count: 9, bytes: 58000 },
                    { frequency_mhz: 5745, channel: 149, peak_dbm: -55 + jitter(7, 2), avg_dbm: -59, noise_dbm: -96, packet_count: 28, mgmt_count: 6, data_count: 18, ctrl_count: 4, bytes: 18400 },
                ];

                ingestBatch({
                    latest: aps,
                    samples: aps,
                    frame_count: aps.length * 2,
                    raw_packet_count: bins.reduce((s, b) => s + b.packet_count, 0),
                    raw_bytes: bins.reduce((s, b) => s + b.bytes, 0),
                    spectrum_bins: bins,
                    window_ms: 250,
                    current_channel: [1, 6, 11, 36, 149][tick % 5],
                    channel_lock: channelLockRef.current,
                });
            };

            // Seed initial waterfall history quickly, then run at 4 Hz (250ms)
            for (let i = 0; i < 16; i++) emitDemoSweep();
            const timer = window.setInterval(emitDemoSweep, 250);
            return () => window.clearInterval(timer);
        }
        let cancelled = false;
        const unlisteners: UnlistenFn[] = [];

        async function subscribe() {
            const unBatch = await listen<BeaconBatch>("beacon-batch", (event) => {
                if (cancelled) return;
                ingestBatch(event.payload);
            });

            if (cancelled) {
                unBatch();
                return;
            }
            unlisteners.push(unBatch);

            const unStopped = await listen<CaptureStoppedEvent>("capture-stopped", (event) => {
                if (cancelled) return;
                setIsCapturing(false);
                setPacketsPerSec(0);
                setRawPacketsPerSec(0);
                setRawBytesPerSec(0);
                setCurrentChannel(0);
                if (event.payload.error) {
                    setError(event.payload.error);
                }
            });

            if (cancelled) {
                unStopped();
                return;
            }
            unlisteners.push(unStopped);
        }

        void subscribe();

        return () => {
            cancelled = true;
            for (const unlisten of unlisteners) {
                unlisten();
            }
        };
    }, [ingestBatch]);

    const startCapture = useCallback(async (interfaceName?: string) => {
        if (!isTauriRuntime()) {
            setError("Aether native backend is unavailable in standalone browser preview.");
            return;
        }
        const iface = (interfaceName || selectedInterfaceRef.current || "wlan0").trim();
        setIsTransitioning(true);
        setError(null);

        try {
            const status = await invoke<CaptureStatus>("start_capture", {
                interfaceName: iface,
                channelLock: channelLockRef.current,
            });
            setSelectedInterfaceState(status.interface_name || iface);
            setIsCapturing(status.active);
            setChannelLockState(status.channel_lock ?? channelLockRef.current);
            setCurrentChannel(status.current_channel ?? 0);
        } catch (err: unknown) {
            setError(formatTauriError(err));
            try {
                const real = await invoke<CaptureStatus>("capture_status");
                setIsCapturing(real.active);
                if (real.active && real.interface_name) {
                    setSelectedInterfaceState(real.interface_name);
                }
            } catch {
                setIsCapturing(false);
            }
        } finally {
            setIsTransitioning(false);
        }
    }, []);

    const stopCapture = useCallback(async () => {
        if (!isTauriRuntime()) {
            setIsCapturing(false);
            return;
        }
        setIsTransitioning(true);
        setError(null);
        try {
            await invoke<CaptureStatus>("stop_capture");
            setIsCapturing(false);
            setPacketsPerSec(0);
            setRawPacketsPerSec(0);
            setRawBytesPerSec(0);
            setCurrentChannel(0);
        } catch (err: unknown) {
            setError(formatTauriError(err));
        } finally {
            setIsTransitioning(false);
        }
    }, []);

    const setChannelLock = useCallback(async (channel: number | null) => {
        const normalized = channel && channel > 0 ? channel : null;
        setChannelLockState(normalized);
        if (!isTauriRuntime()) return;

        try {
            const status = await invoke<CaptureStatus>("set_channel_lock", {
                channel: normalized,
                interfaceName: selectedInterfaceRef.current,
            });
            setChannelLockState(status.channel_lock ?? normalized);
            if (status.current_channel) {
                setCurrentChannel(status.current_channel);
            }
        } catch (err: unknown) {
            setError(formatTauriError(err));
        }
    }, []);

    const value = useMemo<UseBeaconCaptureResult>(
        () => ({
            beacons,
            beaconStream,
            apRssiHistory,
            spectrumBins,
            spectrumSweepId,
            isCapturing,
            isTransitioning,
            selectedInterface,
            setSelectedInterface,
            interfaces,
            isRefreshingInterfaces,
            refreshInterfaces,
            envInfo,
            channelLock,
            currentChannel,
            setChannelLock,
            packetsPerSec,
            rawPacketsPerSec,
            rawBytesPerSec,
            frameBreakdown,
            totalFrames,
            totalRawPackets,
            error,
            clearError,
            clearBeacons,
            startCapture,
            stopCapture,
        }),
        [
            beacons,
            beaconStream,
            apRssiHistory,
            spectrumBins,
            spectrumSweepId,
            isCapturing,
            isTransitioning,
            selectedInterface,
            setSelectedInterface,
            interfaces,
            isRefreshingInterfaces,
            refreshInterfaces,
            envInfo,
            channelLock,
            currentChannel,
            setChannelLock,
            packetsPerSec,
            rawPacketsPerSec,
            rawBytesPerSec,
            frameBreakdown,
            totalFrames,
            totalRawPackets,
            error,
            clearError,
            clearBeacons,
            startCapture,
            stopCapture,
        ]
    );

    return (
        <BeaconCaptureContext.Provider value={value}>
            {children}
        </BeaconCaptureContext.Provider>
    );
}

export function useBeaconCapture(): UseBeaconCaptureResult {
    const context = useContext(BeaconCaptureContext);
    if (!context) {
        throw new Error("useBeaconCapture must be used within a BeaconCaptureProvider");
    }
    return context;
}
