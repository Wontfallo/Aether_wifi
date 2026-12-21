import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { createPortal } from "react-dom";
import { useSearchParams } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import {
    ShieldAlert,
    Zap,
    Square,
    AlertTriangle,
    CheckCircle2,
    Loader2,
    RefreshCw,
    Copy,
    Check,
    Radio,
    Send,
    X,
    KeyRound,
    Cpu,
    Rocket,
    FolderOpen,
    Unlock,
    Lock,
    Thermometer,
    Timer,
    ChevronDown,
    Ghost,
    Play,
    ShieldCheck,
} from "lucide-react";
import {
    formatTauriError,
    isTauriRuntime,
    type AuditEngine,
    type CapturedPcapInfo,
    type CaptureOperationStatus,
    type CrackEnvironment,
    type CrackedEntry,
    type DeauthResult,
    type HandshakeResult,
    type HashExtractionResult,
    type HashcatAttackMode,
    type HashcatCrackOptions,
    type HashcatResult,
    type HashcatStatusEvent,
    type AttackCatalog,
    type AttackMode,
    type AttackPlan,
    type AttackResultInfo,
    type AttackSelection,
    type AuditAutomationRequest,
    type AuditRunResult,
    type AuditStatusEvent,
} from "../types/capture";
import { useBeaconCapture } from "../hooks/useBeaconCapture";
import { AttackMatrix, type AttackPreset } from "../components/audit/AttackMatrix";
import { PwnagotchiPanel } from "../components/audit/PwnagotchiPanel";
import { cn } from "../components/ui/tooltip";

type AuditPhase =
    | "idle"
    | "setup"
    | "deauth"
    | "capturing"
    | "waiting"
    | "complete"
    | "error"
    | "stopped";

const PIPELINE_STEPS: { id: AuditPhase; label: string }[] = [
    { id: "setup", label: "Arm & Tune" },
    { id: "deauth", label: "Deauth Burst" },
    { id: "capturing", label: "EAPOL Listen" },
    { id: "complete", label: "PCAP Saved" },
];

function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
}

function formatSpeed(speedHps?: number | null): string {
    if (!speedHps || speedHps <= 0) return "—";
    if (speedHps >= 1_000_000_000) return `${(speedHps / 1_000_000_000).toFixed(2)} GH/s`;
    if (speedHps >= 1_000_000) return `${(speedHps / 1_000_000).toFixed(2)} MH/s`;
    if (speedHps >= 1_000) return `${(speedHps / 1_000).toFixed(2)} kH/s`;
    return `${speedHps} H/s`;
}

function formatDuration(seconds?: number | null): string {
    if (seconds === undefined || seconds === null || seconds < 0) return "—";
    const s = Math.floor(seconds);
    if (s < 60) return `${s}s`;
    const m = Math.floor(s / 60);
    if (m < 60) return `${m}m ${s % 60}s`;
    const h = Math.floor(m / 60);
    return `${h}h ${m % 60}m`;
}

function formatModified(ms: number): string {
    if (ms <= 0) return "—";
    return new Date(ms).toLocaleString([], {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
    });
}

function engineBadge(engine: string | null | undefined): string {
    switch (engine) {
        case "hcxdumptool":
            return "hcxdumptool";
        case "bettercap":
            return "bettercap";
        case "native":
            return "native Rust";
        default:
            return engine || "engine";
    }
}

export function Audit() {
    const [searchParams] = useSearchParams();
    const { beacons, selectedInterface, interfaces, envInfo } = useBeaconCapture();

    const [targetBssid, setTargetBssid] = useState(() =>
        (searchParams.get("bssid") || "").toUpperCase()
    );
    const [targetChannel, setTargetChannel] = useState<number | null>(() => {
        const ch = Number(searchParams.get("ch"));
        return ch > 0 ? ch : null;
    });
    const [interfaceName, setInterfaceName] = useState(selectedInterface);
    const [deauthCount, setDeauthCount] = useState(5);
    const [engine, setEngine] = useState<AuditEngine>("auto");
    const [phase, setPhase] = useState<AuditPhase>("idle");
    const [statusMessage, setStatusMessage] = useState("");
    const [progress, setProgress] = useState(0);
    const [pcapFiles, setPcapFiles] = useState<CapturedPcapInfo[]>([]);
    const [loadingLoot, setLoadingLoot] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [isEapolCapturing, setIsEapolCapturing] = useState(false);
    const [isSendingDeauth, setIsSendingDeauth] = useState(false);
    const [copiedPath, setCopiedPath] = useState<string | null>(null);
    const [attempt, setAttempt] = useState(0);
    const [messagesSeen, setMessagesSeen] = useState<number[]>([]);
    const [eapolFrames, setEapolFrames] = useState(0);
    const [learnedClients, setLearnedClients] = useState<string[]>([]);
    const [pmkid, setPmkid] = useState<string | null>(null);
    const [activeEngine, setActiveEngine] = useState<string | null>(null);
    const [activeHashFile, setActiveHashFile] = useState<string | null>(null);

    // Loot Chest / hashcat automation state
    const [crackEnv, setCrackEnv] = useState<CrackEnvironment | null>(null);
    const [loadingCrackEnv, setLoadingCrackEnv] = useState(false);
    const [wordlist, setWordlist] = useState("");
    const [customWordlist, setCustomWordlist] = useState("");
    const [autoCrack, setAutoCrack] = useState<boolean>(() => {
        try {
            const saved = window.localStorage.getItem("aether.audit.autoCrack");
            return saved === null ? true : saved === "true";
        } catch {
            return true;
        }
    });
    const [optimizedKernel, setOptimizedKernel] = useState(true);
    const [workloadProfile, setWorkloadProfile] = useState(3);

    // Advanced hashcat attack options
    const [attackMode, setAttackMode] = useState<HashcatAttackMode>("wordlist");
    const [ruleFile, setRuleFile] = useState("");
    const [customRuleFile, setCustomRuleFile] = useState("");
    const [customMask, setCustomMask] = useState("");
    const [charsetLower, setCharsetLower] = useState(true);
    const [charsetUpper, setCharsetUpper] = useState(true);
    const [charsetDigits, setCharsetDigits] = useState(true);
    const [charsetSymbols, setCharsetSymbols] = useState(true);
    const [customCharsetExtra, setCustomCharsetExtra] = useState("");
    const [maskMinLength, setMaskMinLength] = useState(6);
    const [maskMaxLength, setMaskMaxLength] = useState(8);
    const [hashcat, setHashcat] = useState<HashcatStatusEvent | null>(null);
    const [crackedEntries, setCrackedEntries] = useState<CrackedEntry[]>([]);
    const [isStartingCrack, setIsStartingCrack] = useState(false);
    const [busyLootPath, setBusyLootPath] = useState<string | null>(null);
    const [selectedLootPath, setSelectedLootPath] = useState<string | null>(null);
    const [showLootSettings, setShowLootSettings] = useState(true);

    // ── Wifite-style automated audit state ─────────────────────────
    const [activeTab, setActiveTab] = useState<"audit" | "pwnagotchi">("audit");
    const [attackCatalog, setAttackCatalog] = useState<AttackCatalog | null>(null);
    const [attackModes, setAttackModes] = useState<Record<string, AttackMode>>(() => {
        try {
            const raw = window.localStorage.getItem("aether.audit.attackModes");
            if (raw) {
                const parsed = JSON.parse(raw) as Record<string, unknown>;
                const clean: Record<string, AttackMode> = {};
                for (const [key, value] of Object.entries(parsed)) {
                    if (value === "auto" || value === "include" || value === "exclude") {
                        clean[key] = value;
                    }
                }
                return clean;
            }
        } catch {
            // ignore storage errors
        }
        return {};
    });
    const [autoSelect, setAutoSelect] = useState<boolean>(() => {
        try {
            return window.localStorage.getItem("aether.audit.autoSelect") !== "false";
        } catch {
            return true;
        }
    });
    const [plan, setPlan] = useState<AttackPlan | null>(null);
    const [planLoading, setPlanLoading] = useState(false);
    const [protocolOverride, setProtocolOverride] = useState<"" | "WEP" | "WPA2" | "WPA3">("");
    const [wpsOverride, setWpsOverride] = useState<"auto" | "yes" | "no">("auto");
    const [wepPps, setWepPps] = useState(600);
    const [wepIvThreshold, setWepIvThreshold] = useState(10000);
    const [wepTimeoutSecs, setWepTimeoutSecs] = useState(600);
    const [wpsTool, setWpsTool] = useState<"auto" | "reaver" | "bully">("auto");
    const [wpsPixieTimeoutSecs, setWpsPixieTimeoutSecs] = useState(300);
    const [wpsIgnoreLocks, setWpsIgnoreLocks] = useState(false);
    const [wpaTimeoutSecs, setWpaTimeoutSecs] = useState(120);
    const [showTuning, setShowTuning] = useState(false);
    const [automationStatus, setAutomationStatus] = useState<AuditStatusEvent | null>(null);
    const [automationResults, setAutomationResults] = useState<AttackResultInfo[]>([]);
    const [isAutomationRunning, setIsAutomationRunning] = useState(false);
    const [pwnagotchiRunning, setPwnagotchiRunning] = useState(false);

    const lootPanelRef = useRef<HTMLDivElement>(null);

    // Floating Quick Select popover (anchored above/below the trigger, moves
    // with scroll/resize so it never gets clipped inside the scroll panel).
    const [quickSelectOpen, setQuickSelectOpen] = useState(false);
    const [quickSelectRect, setQuickSelectRect] = useState<{
        left: number;
        top: number;
        width: number;
        maxHeight: number;
    } | null>(null);
    const quickSelectBtnRef = useRef<HTMLButtonElement>(null);
    const quickSelectMenuRef = useRef<HTMLDivElement>(null);

    const resetCaptureTelemetry = useCallback(() => {
        setAttempt(0);
        setMessagesSeen([]);
        setEapolFrames(0);
        setLearnedClients([]);
        setPmkid(null);
        setActiveEngine(null);
        setActiveHashFile(null);
    }, []);

    const targetBssidRef = useRef(targetBssid);
    targetBssidRef.current = targetBssid;

    // Latest-value refs for callbacks fired from event listeners
    const autoCrackRef = useRef(autoCrack);
    autoCrackRef.current = autoCrack;
    const wordlistRef = useRef(wordlist);
    wordlistRef.current = wordlist;
    const customWordlistRef = useRef(customWordlist);
    customWordlistRef.current = customWordlist;
    const optimizedRef = useRef(optimizedKernel);
    optimizedRef.current = optimizedKernel;
    const workloadRef = useRef(workloadProfile);
    workloadRef.current = workloadProfile;
    const crackEnvRef = useRef<CrackEnvironment | null>(crackEnv);
    crackEnvRef.current = crackEnv;
    const envInfoRef = useRef(envInfo);
    envInfoRef.current = envInfo;
    const hashcatRef = useRef<HashcatStatusEvent | null>(hashcat);
    hashcatRef.current = hashcat;

    const charsetCombined = useMemo(() => {
        const parts = [
            charsetLower ? "?l" : "",
            charsetUpper ? "?u" : "",
            charsetDigits ? "?d" : "",
            charsetSymbols ? "?s" : "",
            customCharsetExtra.trim(),
        ];
        return parts.join("");
    }, [charsetLower, charsetUpper, charsetDigits, charsetSymbols, customCharsetExtra]);

    const hashcatOptions = useMemo<HashcatCrackOptions>(() => {
        const needsWordlist = attackMode !== "mask";
        const minLen = Math.max(1, Math.min(64, Math.round(maskMinLength)));
        const maxLen = Math.max(minLen, Math.min(64, Math.round(maskMaxLength)));
        const usingCustomMask = customMask.trim().length > 0;
        const autoMask = charsetCombined ? "?1".repeat(maxLen) : "";
        const maskValue = usingCustomMask ? customMask.trim() : autoMask;
        return {
            attackMode,
            ruleFile: needsWordlist ? customRuleFile.trim() || ruleFile || null : null,
            mask: needsWordlist && attackMode === "wordlist" ? null : maskValue || null,
            customCharset1:
                attackMode === "wordlist"
                    ? null
                    : charsetCombined || null,
            increment: !usingCustomMask && minLen !== maxLen,
            incrementMin: !usingCustomMask && minLen !== maxLen ? minLen : null,
            incrementMax: !usingCustomMask && minLen !== maxLen ? maxLen : null,
        };
    }, [
        attackMode,
        ruleFile,
        customRuleFile,
        customMask,
        charsetCombined,
        maskMinLength,
        maskMaxLength,
    ]);

    const hashcatOptionsRef = useRef(hashcatOptions);
    hashcatOptionsRef.current = hashcatOptions;

    useEffect(() => {
        try {
            window.localStorage.setItem("aether.audit.autoCrack", String(autoCrack));
        } catch {
            // localStorage unavailable (private mode / non-webview) — ignore.
        }
    }, [autoCrack]);

    // Keep interface synced with top-bar selection when idle
    useEffect(() => {
        if (!isEapolCapturing && !isSendingDeauth) {
            setInterfaceName(selectedInterface);
        }
    }, [selectedInterface, isEapolCapturing, isSendingDeauth]);

    // Sync target from Dashboard quick-action link
    useEffect(() => {
        const bssid = searchParams.get("bssid");
        const ch = Number(searchParams.get("ch"));
        if (bssid) {
            setTargetBssid(bssid.toUpperCase());
            setProtocolOverride("");
            setWpsOverride("auto");
        }
        if (ch > 0) setTargetChannel(ch);
    }, [searchParams]);

    const loadCapturedPcaps = useCallback(async () => {
        if (!isTauriRuntime()) return;
        setLoadingLoot(true);
        try {
            const list = await invoke<CapturedPcapInfo[]>("list_captured_pcaps");
            setPcapFiles(list);
        } catch (err: unknown) {
            setError(formatTauriError(err));
        } finally {
            setLoadingLoot(false);
        }
    }, []);

    const loadCrackEnvironment = useCallback(async () => {
        if (!isTauriRuntime()) return;
        setLoadingCrackEnv(true);
        try {
            const env = await invoke<CrackEnvironment>("get_crack_environment");
            setCrackEnv(env);
            setWordlist((prev) => {
                if (prev) return prev;
                const rockyou = env.wordlists.find((w) =>
                    w.label.toLowerCase().includes("rockyou")
                );
                return (rockyou ?? env.wordlists[0])?.path ?? "";
            });
        } catch (err: unknown) {
            setError(formatTauriError(err));
        } finally {
            setLoadingCrackEnv(false);
        }
    }, []);

    useEffect(() => {
        void loadCapturedPcaps();
        void loadCrackEnvironment();
    }, [loadCapturedPcaps, loadCrackEnvironment]);

    const startCrackForHash = useCallback(
        async (hashPath: string, wordlistOverride?: string, silent = false) => {
            if (!isTauriRuntime()) return;
            const opts = hashcatOptionsRef.current;
            const needsWordlist = opts.attackMode !== "mask";
            const wl = needsWordlist
                ? (
                      wordlistOverride ??
                      (customWordlistRef.current.trim() || wordlistRef.current || "")
                  ).trim()
                : "";
            if (needsWordlist && !wl) {
                if (!silent) setError("Choose a wordlist before launching hashcat.");
                return;
            }
            if (hashcatRef.current?.running) {
                if (!silent) {
                    setError("A hashcat session is already running. Stop it before starting another.");
                }
                return;
            }
            try {
                setIsStartingCrack(true);
                const result = await invoke<HashcatResult>("start_hashcat_crack", {
                    hashFile: hashPath,
                    wordlist: wl,
                    optimizedKernel: optimizedRef.current,
                    workloadProfile: workloadRef.current,
                    options: opts,
                });
                setSelectedLootPath((prev) => prev ?? hashPath);
                setCrackedEntries([]);
                setHashcat((prev) => {
                    if (prev?.running) return prev;
                    return {
                        running: true,
                        hash_file: hashPath,
                        wordlist: wl || null,
                        cracked_file: result.cracked_file ?? null,
                        phase: "starting",
                        message: result.message || "Launching hashcat mode 22000…",
                        progress: 0,
                        status_code: null,
                        recovered: 0,
                        total_hashes: null,
                        speed_hps: null,
                        eta_secs: null,
                        time_running: null,
                        devices: [],
                        cracked: [],
                        error: null,
                    };
                });
            } catch (err: unknown) {
                if (!silent) setError(formatTauriError(err));
            } finally {
                setIsStartingCrack(false);
            }
        },
        []
    );

    const extractHashFromPcap = useCallback(
        async (pcapPath: string, thenCrack: boolean, silent = false) => {
            if (!isTauriRuntime()) return;
            setBusyLootPath(pcapPath);
            try {
                const result = await invoke<HashExtractionResult>("extract_hash_file", {
                    pcapPath,
                });
                if (!result.hashes || result.hashes.length === 0) {
                    if (!silent) {
                        setError(
                            "No complete WPA handshake or PMKID could be extracted from this capture."
                        );
                    }
                    return;
                }
                await loadCapturedPcaps();
                if (thenCrack) {
                    const opts = hashcatOptionsRef.current;
                    const wl =
                        customWordlistRef.current.trim() || wordlistRef.current || "";
                    if (opts.attackMode !== "mask" && !wl) {
                        if (!silent) {
                            setShowLootSettings(true);
                            setError(
                                "Hash extracted to .22000 — choose a wordlist and press Crack to start hashcat."
                            );
                        }
                        return;
                    }
                    await startCrackForHash(result.hash_file, wl, silent);
                }
            } catch (err: unknown) {
                if (!silent) setError(formatTauriError(err));
            } finally {
                setBusyLootPath(null);
            }
        },
        [loadCapturedPcaps, startCrackForHash]
    );

    // Leak-proof EAPOL status event subscription
    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        let unlisten: UnlistenFn | null = null;

        listen<CaptureOperationStatus>("eapol-status", (event) => {
            if (cancelled) return;
            const status = event.payload;
            const incomingPhase = status.phase as AuditPhase;
            setPhase(incomingPhase);
            setStatusMessage(status.message);
            setProgress(status.progress);
            if (status.engine) setActiveEngine(status.engine);
            if (status.hash_file !== undefined && status.hash_file !== null) {
                setActiveHashFile(status.hash_file);
            }
            if (status.attempt !== undefined && status.attempt !== null) {
                setAttempt(status.attempt);
            }
            if (status.messages_seen) {
                setMessagesSeen(status.messages_seen);
            }
            if (status.eapol_frames !== undefined && status.eapol_frames !== null) {
                setEapolFrames(status.eapol_frames);
            }
            if (status.clients && status.clients.length > 0) {
                setLearnedClients(status.clients);
            }
            if (status.pmkid !== undefined) {
                setPmkid(status.pmkid);
            }

            if (incomingPhase === "complete") {
                setIsEapolCapturing(false);
                setProgress(1);
                void loadCapturedPcaps();

                // Post-processing step: extract hash + fire up hashcat automatically
                if (!autoCrackRef.current) return;
                const hc = Boolean(
                    crackEnvRef.current?.hashcat_installed ??
                        envInfoRef.current?.tools.hashcat
                );
                const canExtract = Boolean(
                    crackEnvRef.current?.hcxpcapngtool_installed ??
                        envInfoRef.current?.tools.hcxpcapngtool
                );
                const wl = customWordlistRef.current.trim() || wordlistRef.current;
                const needsWordlist =
                    hashcatOptionsRef.current.attackMode !== "mask";
                if (!hc || (needsWordlist && !wl) || hashcatRef.current?.running) return;

                if (status.hash_file) {
                    void startCrackForHash(status.hash_file, wl, true);
                } else if (status.pcap_path && canExtract) {
                    void extractHashFromPcap(status.pcap_path, true, true);
                }
            } else if (incomingPhase === "error") {
                setIsEapolCapturing(false);
                setError(status.message);
            } else if (incomingPhase === "stopped") {
                setIsEapolCapturing(false);
                setProgress(0);
                void loadCapturedPcaps();
            }
        }).then((fn) => {
            if (cancelled) {
                fn();
            } else {
                unlisten = fn;
            }
        });

        return () => {
            cancelled = true;
            if (unlisten) unlisten();
        };
    }, [loadCapturedPcaps, startCrackForHash, extractHashFromPcap]);

    // Hashcat live status event subscription
    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        let unlisten: UnlistenFn | null = null;

        listen<HashcatStatusEvent>("hashcat-status", (event) => {
            if (cancelled) return;
            const status = event.payload;
            setHashcat(status);
            if (status.cracked && status.cracked.length > 0) {
                setCrackedEntries(status.cracked);
            }
            if (["cracked", "exhausted", "stopped", "error"].includes(status.phase)) {
                void loadCapturedPcaps();
            }
        }).then((fn) => {
            if (cancelled) {
                fn();
            } else {
                unlisten = fn;
            }
        });

        return () => {
            cancelled = true;
            if (unlisten) unlisten();
        };
    }, [loadCapturedPcaps]);

    // Automated audit live status event subscription
    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        let unlisten: UnlistenFn | null = null;

        listen<AuditStatusEvent>("audit-status", (event) => {
            if (cancelled) return;
            const status = event.payload;
            setAutomationStatus(status);
            if (status.results && status.results.length > 0) {
                setAutomationResults(status.results);
            } else if (status.result) {
                const nextResult = status.result;
                setAutomationResults((prev) => {
                    const next = [...prev];
                    const idx = next.findIndex(
                        (r) => r.attack_id === nextResult.attack_id
                    );
                    if (idx >= 0) next[idx] = nextResult;
                    else next.push(nextResult);
                    return next;
                });
            }
            if (["complete", "stopped", "error"].includes(status.phase)) {
                setIsAutomationRunning(false);
                setPhase("idle");
                void loadCapturedPcaps();
                if (status.phase === "error") {
                    setError(status.message);
                }
                if (status.phase === "complete" && status.success) {
                    const winning =
                        status.result ??
                        status.results?.find((r) => r.success) ??
                        null;
                    if (winning?.hash_file && autoCrackRef.current) {
                        const hc = Boolean(
                            crackEnvRef.current?.hashcat_installed ??
                                envInfoRef.current?.tools.hashcat
                        );
                        const wl =
                            customWordlistRef.current.trim() || wordlistRef.current;
                        const needsWordlist =
                            hashcatOptionsRef.current.attackMode !== "mask";
                        if (
                            hc &&
                            (!needsWordlist || wl) &&
                            !hashcatRef.current?.running
                        ) {
                            void startCrackForHash(winning.hash_file, wl, true);
                        }
                    }
                }
            }
        }).then((fn) => {
            if (cancelled) fn();
            else unlisten = fn;
        });

        return () => {
            cancelled = true;
            if (unlisten) unlisten();
        };
    }, [loadCapturedPcaps, startCrackForHash]);

    const discoveredList = useMemo(
        () => Array.from(beacons.values()).sort((a, b) => b.rssi - a.rssi),
        [beacons]
    );

    useEffect(() => {
        if (!quickSelectOpen) return;
        const updatePosition = () => {
            const btn = quickSelectBtnRef.current;
            if (!btn) return;
            const rect = btn.getBoundingClientRect();
            const viewportW = window.innerWidth;
            const viewportH = window.innerHeight;
            const width = Math.min(
                Math.max(rect.width, 320),
                Math.max(240, viewportW - 16)
            );
            const spaceBelow = viewportH - rect.bottom - 12;
            const spaceAbove = rect.top - 12;
            const openUp = spaceBelow < 200 && spaceAbove > spaceBelow;
            const maxHeight = Math.max(
                140,
                Math.min(320, openUp ? spaceAbove - 8 : spaceBelow - 8)
            );
            const top = openUp
                ? Math.max(8, rect.top - maxHeight - 6)
                : Math.min(
                      Math.max(8, viewportH - maxHeight - 8),
                      rect.bottom + 6
                  );
            const left = Math.min(
                Math.max(8, rect.left),
                Math.max(8, viewportW - width - 8)
            );
            setQuickSelectRect({ left, top, width, maxHeight });
        };
        updatePosition();
        window.addEventListener("resize", updatePosition);
        window.addEventListener("scroll", updatePosition, true);
        return () => {
            window.removeEventListener("resize", updatePosition);
            window.removeEventListener("scroll", updatePosition, true);
        };
    }, [quickSelectOpen, discoveredList.length]);

    useEffect(() => {
        if (!quickSelectOpen) return;
        const handlePointerDown = (event: PointerEvent) => {
            const target = event.target as Node | null;
            if (!target) return;
            if (quickSelectBtnRef.current?.contains(target)) return;
            if (quickSelectMenuRef.current?.contains(target)) return;
            setQuickSelectOpen(false);
        };
        const handleKeyDown = (event: KeyboardEvent) => {
            if (event.key === "Escape") setQuickSelectOpen(false);
        };
        document.addEventListener("pointerdown", handlePointerDown, true);
        document.addEventListener("keydown", handleKeyDown);
        return () => {
            document.removeEventListener("pointerdown", handlePointerDown, true);
            document.removeEventListener("keydown", handleKeyDown);
        };
    }, [quickSelectOpen]);

    useEffect(() => {
        if (discoveredList.length === 0) setQuickSelectOpen(false);
    }, [discoveredList.length]);

    const wirelessIfaces = useMemo(
        () => interfaces.filter((i) => i.is_wireless),
        [interfaces]
    );

    const targetBeacon = useMemo(
        () =>
            discoveredList.find(
                (b) => b.bssid.toUpperCase() === targetBssid.trim().toUpperCase()
            ),
        [discoveredList, targetBssid]
    );

    // Resolve channel automatically from beacon map if user typed a known BSSID
    const resolvedChannel = useMemo(() => {
        if (targetChannel && targetChannel > 0) return targetChannel;
        return targetBeacon?.channel ?? null;
    }, [targetChannel, targetBeacon]);

    const targetClients = useMemo(
        () => targetBeacon?.clients ?? [],
        [targetBeacon]
    );

    const effectiveSecurity = useMemo(() => {
        if (protocolOverride) return protocolOverride;
        return targetBeacon?.security ?? null;
    }, [protocolOverride, targetBeacon]);

    const effectiveWps = useMemo(() => {
        if (wpsOverride === "yes") return true;
        if (wpsOverride === "no") return false;
        return Boolean(targetBeacon?.wps);
    }, [wpsOverride, targetBeacon]);

    const selectionPayload = useMemo<AttackSelection>(() => {
        const include = Object.entries(attackModes)
            .filter(([, mode]) => mode === "include")
            .map(([id]) => id);
        const exclude = Object.entries(attackModes)
            .filter(([, mode]) => mode === "exclude")
            .map(([id]) => id);
        return { autoSelect, include, exclude };
    }, [attackModes, autoSelect]);

    useEffect(() => {
        try {
            window.localStorage.setItem("aether.audit.attackModes", JSON.stringify(attackModes));
        } catch {
            // ignore storage errors
        }
    }, [attackModes]);

    useEffect(() => {
        try {
            window.localStorage.setItem("aether.audit.autoSelect", String(autoSelect));
        } catch {
            // ignore storage errors
        }
    }, [autoSelect]);

    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        invoke<AttackCatalog>("get_attack_catalog")
            .then((catalog) => {
                if (!cancelled) setAttackCatalog(catalog);
            })
            .catch((err: unknown) => {
                if (!cancelled) setError(formatTauriError(err));
            });
        return () => {
            cancelled = true;
        };
    }, []);

    useEffect(() => {
        if (!isTauriRuntime()) return;
        let cancelled = false;
        setPlanLoading(true);
        const timer = window.setTimeout(() => {
            invoke<AttackPlan>("plan_audit_attacks", {
                security: effectiveSecurity,
                wpsAdvertised: effectiveWps,
                selection: selectionPayload,
            })
                .then((next) => {
                    if (!cancelled) setPlan(next);
                })
                .catch((err: unknown) => {
                    if (!cancelled) setError(formatTauriError(err));
                })
                .finally(() => {
                    if (!cancelled) setPlanLoading(false);
                });
        }, 120);
        return () => {
            cancelled = true;
            window.clearTimeout(timer);
        };
    }, [effectiveSecurity, effectiveWps, selectionPayload]);

    const hcxAvailable = !!envInfo?.tools.hcxdumptool && !!envInfo?.tools.hcxpcapngtool;
    const hashcatAvailable = Boolean(crackEnv?.hashcat_installed ?? envInfo?.tools.hashcat);
    const hcxpcapngAvailable = Boolean(
        crackEnv?.hcxpcapngtool_installed ?? envInfo?.tools.hcxpcapngtool
    );

    const effectiveWordlist = customWordlist.trim() || wordlist;
    const selectedWordlistOption = crackEnv?.wordlists.find(
        (w) => w.path === effectiveWordlist
    );

    const handleOneClickCapture = useCallback(async () => {
        const cleanBssid = targetBssid.trim().toUpperCase();
        if (!cleanBssid) {
            setError("Enter or select a target BSSID first.");
            return;
        }
        if (!isTauriRuntime()) {
            setError("Audit commands require the native Tauri backend.");
            return;
        }

        setError(null);
        resetCaptureTelemetry();
        setPhase("setup");
        setStatusMessage("Initiating automated handshake capture (auto-retrying)…");
        setProgress(0.1);
        setIsEapolCapturing(true);

        try {
            const result = await invoke<HandshakeResult>("one_click_capture", {
                interfaceName: interfaceName.trim(),
                bssid: cleanBssid,
                deauthCount,
                channel: resolvedChannel,
                clients: targetClients,
                engine,
                frequencyMhz: targetBeacon?.frequency_mhz ?? null,
                ssid: targetBeacon?.ssid || null,
            });
            if (result.pcap_path) setActiveHashFile(result.hash_file ?? null);
            if (result.engine) setActiveEngine(result.engine);
            if (result.message) setStatusMessage(result.message);
        } catch (err: unknown) {
            setError(formatTauriError(err));
            setPhase("error");
            setIsEapolCapturing(false);
        }
    }, [
        targetBssid,
        interfaceName,
        deauthCount,
        resolvedChannel,
        targetClients,
        targetBeacon,
        engine,
        resetCaptureTelemetry,
    ]);

    const handlePassiveListen = useCallback(async () => {
        if (!interfaceName.trim()) {
            setError("Select a monitor interface first.");
            return;
        }
        if (!isTauriRuntime()) {
            setError("Audit commands require the native Tauri backend.");
            return;
        }

        setError(null);
        resetCaptureTelemetry();
        setPhase("setup");
        setStatusMessage("Arming passive EAPOL listener…");
        setProgress(0.05);
        setIsEapolCapturing(true);

        try {
            const result = await invoke<HandshakeResult>("start_eapol_capture", {
                interfaceName: interfaceName.trim(),
                bssid: targetBssid.trim().toUpperCase() || null,
                channel: resolvedChannel,
                engine,
                frequencyMhz: targetBeacon?.frequency_mhz ?? null,
                ssid: targetBeacon?.ssid || null,
            });
            if (result.engine) setActiveEngine(result.engine);
            if (result.hash_file) setActiveHashFile(result.hash_file);
            if (result.message) setStatusMessage(result.message);
        } catch (err: unknown) {
            setError(formatTauriError(err));
            setPhase("error");
            setIsEapolCapturing(false);
        }
    }, [
        interfaceName,
        targetBssid,
        resolvedChannel,
        targetBeacon,
        engine,
        resetCaptureTelemetry,
    ]);

    const handleDeauthOnly = useCallback(async () => {
        const cleanBssid = targetBssid.trim().toUpperCase();
        if (!cleanBssid) {
            setError("Enter or select a target BSSID first.");
            return;
        }
        if (!isTauriRuntime()) {
            setError("Audit commands require the native Tauri backend.");
            return;
        }

        setError(null);
        setIsSendingDeauth(true);
        setPhase("deauth");
        setProgress(0.4);
        setStatusMessage(`Transmitting ${deauthCount} broadcast deauth frames…`);

        try {
            const result = await invoke<DeauthResult>("send_deauth", {
                interfaceName: interfaceName.trim(),
                bssid: cleanBssid,
                count: deauthCount,
                channel: resolvedChannel,
            });
            setStatusMessage(result.message);
            setProgress(1);
            setPhase("complete");
        } catch (err: unknown) {
            setError(formatTauriError(err));
            setPhase("error");
        } finally {
            setIsSendingDeauth(false);
        }
    }, [targetBssid, interfaceName, deauthCount, resolvedChannel]);

    const handleStopCapture = useCallback(async () => {
        if (!isTauriRuntime()) {
            setIsEapolCapturing(false);
            setPhase("idle");
            return;
        }
        try {
            const result = await invoke<HandshakeResult>("stop_eapol_capture");
            if (result.message.toLowerCase().includes("no eapol")) {
                setIsEapolCapturing(false);
                setPhase("idle");
                setProgress(0);
            } else {
                setStatusMessage("Stopping EAPOL capture…");
            }
        } catch (err: unknown) {
            setError(formatTauriError(err));
        }
    }, []);

    const handleAttackModeChange = useCallback(
        (id: string, mode: AttackMode) => {
            setAttackModes((prev) => ({ ...prev, [id]: mode }));
        },
        []
    );

    const handleAttackPreset = useCallback(
        (preset: AttackPreset) => {
            const attacks = attackCatalog?.attacks ?? [];
            setAttackModes((prev) => {
                const next: Record<string, AttackMode> = { ...prev };
                for (const attack of attacks) {
                    if (preset === "auto") next[attack.id] = "auto";
                    else if (preset === "include_all") next[attack.id] = "include";
                    else if (preset === "exclude_wps")
                        next[attack.id] = attack.group === "wps" ? "exclude" : "auto";
                    else if (preset === "exclude_wep")
                        next[attack.id] = attack.group === "wep" ? "exclude" : "auto";
                    else if (preset === "only_wep")
                        next[attack.id] = attack.group === "wep" ? "include" : "exclude";
                    else if (preset === "only_wpa")
                        next[attack.id] = attack.group === "wpa" ? "include" : "exclude";
                    else if (preset === "only_wps")
                        next[attack.id] = attack.group === "wps" ? "include" : "exclude";
                }
                return next;
            });
            setAutoSelect(true);
            if (preset === "only_wep") {
                setProtocolOverride("WEP");
            } else if (preset === "only_wpa") {
                setProtocolOverride("WPA2");
            } else if (preset === "only_wps") {
                setProtocolOverride("WPA2");
                setWpsOverride("yes");
            }
        },
        [attackCatalog]
    );

    const handleRunAutomation = useCallback(async () => {
        const cleanBssid = targetBssid.trim().toUpperCase();
        if (!cleanBssid) {
            setError("Enter or select a target BSSID first.");
            return;
        }
        if (!interfaceName.trim()) {
            setError("Select a wireless interface first.");
            return;
        }
        if (!isTauriRuntime()) {
            setError("Audit commands require the native Tauri backend.");
            return;
        }
        if (!plan || plan.attacks.length === 0) {
            setError("No compatible attacks selected for this target.");
            return;
        }
        setError(null);
        resetCaptureTelemetry();
        setPhase("idle");
        setAutomationStatus(null);
        setAutomationResults([]);
        setIsAutomationRunning(true);

        const request: AuditAutomationRequest = {
            interface: interfaceName.trim(),
            bssid: cleanBssid,
            ssid: targetBeacon?.ssid || null,
            channel: resolvedChannel,
            frequencyMhz: targetBeacon?.frequency_mhz ?? null,
            security: effectiveSecurity,
            wpsAdvertised: effectiveWps,
            clients: targetClients,
            engine,
            selection: selectionPayload,
            wep: {
                pps: wepPps,
                ivThreshold: wepIvThreshold,
                timeoutSecs: wepTimeoutSecs,
                crackRestartSecs: 30,
                staleRestartSecs: 11,
            },
            wps: {
                tool: wpsTool,
                pixieTimeoutSecs: wpsPixieTimeoutSecs,
                ignoreLocks: wpsIgnoreLocks,
            },
            deauthCount,
            listenWindowSecs: 3,
            retryDelayMs: 250,
            wpaTimeoutSecs,
        };

        try {
            const result = await invoke<AuditRunResult>("start_audit_automation", {
                request,
            });
            setAutomationStatus({
                phase: "setup",
                message: result.message,
                overall_progress: 0,
                attack_total: result.plan.attacks.length,
                attack_index: 0,
                plan: result.plan.attacks,
                results: [],
            });
        } catch (err: unknown) {
            setError(formatTauriError(err));
            setIsAutomationRunning(false);
        }
    }, [
        targetBssid,
        interfaceName,
        plan,
        resetCaptureTelemetry,
        targetBeacon,
        resolvedChannel,
        effectiveSecurity,
        effectiveWps,
        targetClients,
        engine,
        selectionPayload,
        wepPps,
        wepIvThreshold,
        wepTimeoutSecs,
        wpsTool,
        wpsPixieTimeoutSecs,
        wpsIgnoreLocks,
        deauthCount,
        wpaTimeoutSecs,
    ]);

    const handleStopAutomation = useCallback(async () => {
        if (!isTauriRuntime()) {
            setIsAutomationRunning(false);
            return;
        }
        try {
            await invoke("stop_audit_automation");
            setAutomationStatus((prev) =>
                prev ? { ...prev, message: "Stopping automated audit…" } : prev
            );
        } catch (err: unknown) {
            setError(formatTauriError(err));
        }
    }, []);

    const handleStopHashcat = useCallback(async () => {
        if (!isTauriRuntime()) return;
        try {
            await invoke<HashcatResult>("stop_hashcat_crack");
            setHashcat((prev) =>
                prev ? { ...prev, message: "Stopping hashcat…" } : prev
            );
        } catch (err: unknown) {
            setError(formatTauriError(err));
        }
    }, []);

    const handleLootCrack = useCallback(
        async (file: CapturedPcapInfo) => {
            if (file.hash_file) {
                if (
                    hashcatOptions.attackMode !== "mask" &&
                    !effectiveWordlist.trim()
                ) {
                    setShowLootSettings(true);
                    setError("Choose a wordlist before launching hashcat.");
                    return;
                }
                await startCrackForHash(file.hash_file);
            } else {
                await extractHashFromPcap(file.path, true);
            }
        },
        [
            effectiveWordlist,
            hashcatOptions.attackMode,
            startCrackForHash,
            extractHashFromPcap,
        ]
    );

    const handleLootExtract = useCallback(
        async (file: CapturedPcapInfo) => {
            await extractHashFromPcap(file.path, false);
        },
        [extractHashFromPcap]
    );

    const handleSelectLoot = useCallback(async (file: CapturedPcapInfo) => {
        setSelectedLootPath(file.path);
        if (!file.hash_file || !isTauriRuntime()) {
            setCrackedEntries([]);
            return;
        }
        try {
            const entries = await invoke<CrackedEntry[]>("read_cracked_result", {
                hashFile: file.hash_file,
            });
            setCrackedEntries(entries);
        } catch {
            setCrackedEntries([]);
        }
    }, []);

    const openLootChest = useCallback(async () => {
        await loadCapturedPcaps();
        const target = pcapFiles[0];
        if (target && isTauriRuntime()) {
            try {
                await revealItemInDir(target.path);
            } catch {
                // Capability or desktop portal unavailable — copy path instead.
                copyPath(target.path);
            }
        }
        lootPanelRef.current?.scrollIntoView({ behavior: "smooth", block: "start" });
    }, [loadCapturedPcaps, pcapFiles]);

    const copyPath = (path: string) => {
        navigator.clipboard.writeText(path).then(() => {
            setCopiedPath(path);
            window.setTimeout(() => setCopiedPath((c) => (c === path ? null : c)), 1500);
        });
    };

    const normalizedPhase: AuditPhase = phase === "waiting" ? "capturing" : phase;
    const activeStepIndex = PIPELINE_STEPS.findIndex((s) => s.id === normalizedPhase);
    const busy =
        isEapolCapturing || isSendingDeauth || isAutomationRunning || pwnagotchiRunning;
    const displayClients = useMemo(
        () => Array.from(new Set([...targetClients, ...learnedClients])),
        [targetClients, learnedClients]
    );

    const displayedCracked: CrackedEntry[] =
        crackedEntries.length > 0
            ? crackedEntries
            : hashcat?.cracked && hashcat.cracked.length > 0
              ? hashcat.cracked
              : [];

    const hashcatActive = Boolean(hashcat?.running || isStartingCrack);
    const sortedDevices = useMemo(() => {
        if (!crackEnv) return [];
        return [...crackEnv.devices].sort((a, b) =>
            a.is_gpu === b.is_gpu ? 0 : a.is_gpu ? -1 : 1
        );
    }, [crackEnv]);
    const ruleOptions = useMemo(() => crackEnv?.rules ?? [], [crackEnv]);

    return (
        <div className="h-full min-h-0 flex flex-col gap-4">
            {/* Header */}
            <div className="flex flex-wrap items-center justify-between gap-2 shrink-0">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground flex items-center gap-2.5">
                        <ShieldAlert className="w-5 h-5 text-signal-warn" />
                        Audit Suite
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        Wifite-style automated audit — WEP IV attacks, WPA/WPA2 PMKID + 4-way handshake, WPS Pixie Dust → PIN fallback, and Pwnagotchi continuous collection.
                    </p>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                    <div
                        role="tablist"
                        aria-label="Audit mode"
                        className="inline-flex rounded-md border border-border bg-surface-0 p-0.5"
                    >
                        <button
                            type="button"
                            role="tab"
                            aria-selected={activeTab === "audit"}
                            onClick={() => {
                                setActiveTab("audit");
                                setQuickSelectOpen(false);
                            }}
                            className={cn(
                                "h-7 px-2.5 rounded font-mono text-[11px] inline-flex items-center gap-1.5 transition-colors cursor-pointer",
                                activeTab === "audit"
                                    ? "bg-signal-warn/15 text-signal-warn"
                                    : "text-muted-foreground hover:text-foreground"
                            )}
                        >
                            <ShieldAlert className="w-3.5 h-3.5" />
                            Wifite Audit
                        </button>
                        <button
                            type="button"
                            role="tab"
                            aria-selected={activeTab === "pwnagotchi"}
                            onClick={() => {
                                setActiveTab("pwnagotchi");
                                setQuickSelectOpen(false);
                            }}
                            className={cn(
                                "h-7 px-2.5 rounded font-mono text-[11px] inline-flex items-center gap-1.5 transition-colors cursor-pointer",
                                activeTab === "pwnagotchi"
                                    ? "bg-primary/15 text-primary"
                                    : "text-muted-foreground hover:text-foreground"
                            )}
                        >
                            <Ghost className="w-3.5 h-3.5" />
                            Pwnagotchi
                        </button>
                    </div>
                    <button
                        type="button"
                        onClick={() => {
                            setActiveTab("audit");
                            window.setTimeout(() => void openLootChest(), 80);
                        }}
                        className="h-8 px-3 rounded-md bg-primary/12 border border-primary/40 text-primary hover:bg-primary hover:text-primary-foreground transition-colors font-mono text-[11px] inline-flex items-center gap-1.5 cursor-pointer"
                    >
                        <KeyRound className="w-3.5 h-3.5" />
                        Open Loot Chest
                    </button>
                    <span className="px-2.5 py-1 rounded-md bg-signal-warn/10 border border-signal-warn/30 font-mono text-[11px] text-signal-warn">
                        Authorized Targets Only
                    </span>
                </div>
            </div>

            {/* Inline Error Alert */}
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

            <div
                className={cn(
                    "flex-1 min-h-0",
                    activeTab !== "pwnagotchi" && "hidden"
                )}
            >
                <PwnagotchiPanel
                    interfaceName={interfaceName}
                    onInterfaceChange={setInterfaceName}
                    interfaces={interfaces}
                    discoveredBeacons={discoveredList}
                    envInfo={envInfo}
                    disabled={busy}
                    onLootChanged={loadCapturedPcaps}
                    onRunningChange={setPwnagotchiRunning}
                />
            </div>
            {activeTab === "audit" && (
                <>
            {/* Live Pipeline Stepper */}
            {phase !== "idle" && (
                <div className="panel p-4 shrink-0 space-y-3">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                            {phase === "complete" ? (
                                <CheckCircle2 className="w-4 h-4 text-signal-good" />
                            ) : phase === "error" ? (
                                <AlertTriangle className="w-4 h-4 text-danger" />
                            ) : phase === "stopped" ? (
                                <Square className="w-4 h-4 text-muted-foreground" />
                            ) : (
                                <Loader2 className="w-4 h-4 text-signal-warn animate-spin" />
                            )}
                            <span className="font-mono text-xs text-foreground">
                                {statusMessage}
                            </span>
                        </div>
                        <span className="font-mono text-[11px] text-muted-foreground num-tabular">
                            {Math.round(progress * 100)}%
                        </span>
                    </div>

                    <div className="grid grid-cols-4 gap-2">
                        {PIPELINE_STEPS.map((step, idx) => {
                            const done =
                                normalizedPhase === "complete" ||
                                (activeStepIndex >= 0 && idx < activeStepIndex);
                            const current =
                                step.id === normalizedPhase && normalizedPhase !== "complete";
                            return (
                                <div key={step.id} className="space-y-1.5">
                                    <div
                                        className={cn(
                                            "h-1.5 rounded-full transition-colors",
                                            (phase === "error" || phase === "stopped") && current
                                                ? "bg-danger"
                                                : done
                                                    ? "bg-signal-good"
                                                    : current
                                                        ? "bg-signal-warn"
                                                        : "bg-surface-3"
                                        )}
                                    />
                                    <div
                                        className={cn(
                                            "font-mono text-[10px] uppercase tracking-wider",
                                            done
                                                ? "text-signal-good"
                                                : current
                                                    ? "text-signal-warn font-semibold"
                                                    : "text-dim"
                                        )}
                                    >
                                        {step.label}
                                    </div>
                                </div>
                            );
                        })}
                    </div>

                    {/* Live handshake telemetry */}
                    {(activeEngine ||
                        activeHashFile ||
                        attempt > 0 ||
                        messagesSeen.length > 0 ||
                        eapolFrames > 0 ||
                        learnedClients.length > 0 ||
                        pmkid) && (
                        <div className="flex flex-wrap items-center gap-2 pt-1 border-t border-border/60 font-mono text-[10px]">
                            {activeEngine && (
                                <span className="px-1.5 py-0.5 rounded bg-primary/12 border border-primary/40 text-primary">
                                    Engine: {engineBadge(activeEngine)}
                                </span>
                            )}
                            {attempt > 0 && (
                                <span className="px-1.5 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground">
                                    Attempt #{attempt}
                                </span>
                            )}
                            {[1, 2, 3, 4].map((m) => {
                                const seen = messagesSeen.includes(m);
                                return (
                                    <span
                                        key={m}
                                        className={cn(
                                            "px-1.5 py-0.5 rounded border transition-colors",
                                            seen
                                                ? "bg-signal-good/15 border-signal-good/50 text-signal-good"
                                                : "bg-surface-0 border-border text-dim"
                                        )}
                                    >
                                        M{m}
                                    </span>
                                );
                            })}
                            <span className="text-muted-foreground">
                                EAPOL: <span className="text-foreground num-tabular">{eapolFrames}</span>
                            </span>
                            {displayClients.length > 0 && (
                                <span className="text-muted-foreground">
                                    Clients:{" "}
                                    <span className="text-foreground num-tabular">
                                        {displayClients.length}
                                    </span>
                                </span>
                            )}
                            {pmkid && (
                                <span className="px-1.5 py-0.5 rounded bg-primary/15 border border-primary/40 text-primary">
                                    PMKID {pmkid.slice(0, 12)}…
                                </span>
                            )}
                            {activeHashFile && (
                                <span
                                    className="px-1.5 py-0.5 rounded bg-signal-good/12 border border-signal-good/40 text-signal-good"
                                    title={activeHashFile}
                                >
                                    .22000 ready
                                </span>
                            )}
                        </div>
                    )}
                </div>
            )}

            {/* Main Grid */}
            <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-12 gap-4">
                {/* LEFT: Target & Operation Controls */}
                <div className="panel lg:col-span-5 xl:col-span-4 p-4 flex flex-col gap-4 overflow-y-auto">
                    <div className="flex items-center justify-between border-b border-border pb-2.5">
                        <h2 className="font-mono text-xs uppercase tracking-wider text-signal-warn font-semibold">
                            Target Configuration
                        </h2>
                        {resolvedChannel && (
                            <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground">
                                CH {resolvedChannel}
                            </span>
                        )}
                    </div>

                    {/* Interface */}
                    <div>
                        <label
                            htmlFor="audit-iface"
                            className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                        >
                            Monitor Interface
                        </label>
                        {wirelessIfaces.length > 0 ? (
                            <select
                                id="audit-iface"
                                value={interfaceName}
                                disabled={busy}
                                onChange={(e) => setInterfaceName(e.target.value)}
                                className="instrument-input w-full h-9 px-3 text-xs font-mono cursor-pointer disabled:opacity-50"
                            >
                                {wirelessIfaces.map((iface) => (
                                    <option key={iface.name} value={iface.name} className="bg-surface-1">
                                        {iface.name} ({iface.mode})
                                    </option>
                                ))}
                            </select>
                        ) : (
                            <input
                                id="audit-iface"
                                type="text"
                                value={interfaceName}
                                disabled={busy}
                                onChange={(e) => setInterfaceName(e.target.value)}
                                className="instrument-input w-full h-9 px-3 text-xs font-mono disabled:opacity-50"
                            />
                        )}
                    </div>

                    {/* Capture Engine */}
                    <div>
                        <label
                            htmlFor="audit-engine"
                            className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                        >
                            Capture Engine
                        </label>
                        <select
                            id="audit-engine"
                            value={engine}
                            disabled={busy}
                            onChange={(e) => setEngine(e.target.value as AuditEngine)}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono cursor-pointer disabled:opacity-50"
                        >
                            <option value="auto" className="bg-surface-1">
                                Auto — {hcxAvailable ? "hcxdumptool (proven)" : "native Rust fallback"}
                            </option>
                            <option value="hcxdumptool" className="bg-surface-1" disabled={!hcxAvailable}>
                                hcxdumptool + hcxpcapngtool{hcxAvailable ? "" : " (not installed)"}
                            </option>
                            <option value="native" className="bg-surface-1">
                                Native Rust engine (deauth ↔ listen loop)
                            </option>
                            <option
                                value="bettercap"
                                className="bg-surface-1"
                                disabled={!envInfo?.tools.bettercap}
                            >
                                bettercap (experimental){envInfo?.tools.bettercap ? "" : " (not installed)"}
                            </option>
                        </select>
                        <p className="mt-1.5 font-mono text-[10px] leading-relaxed text-dim">
                            {hcxAvailable ? (
                                <>
                                    hcxdumptool {envInfo?.tools.hcxdumptool_version ?? ""} + hcxpcapngtool{" "}
                                    {envInfo?.tools.hcxpcapngtool_version ?? ""} detected. Auto uses
                                    hcxdumptool and falls back to native if it fails.
                                </>
                            ) : envInfo ? (
                                <>
                                    hcxtools not detected — Auto uses the native Rust engine. Install
                                    with <span className="text-muted-foreground">sudo apt install hcxtools</span> for
                                    the proven engine.
                                </>
                            ) : (
                                "Probing external engines…"
                            )}
                        </p>
                    </div>

                    {/* Target BSSID */}
                    <div>
                        <label
                            htmlFor="audit-bssid"
                            className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                        >
                            Target BSSID
                        </label>
                        <input
                            id="audit-bssid"
                            type="text"
                            placeholder="AA:BB:CC:DD:EE:FF"
                            value={targetBssid}
                            disabled={busy}
                            onChange={(e) => {
                                setTargetBssid(e.target.value.toUpperCase());
                                setTargetChannel(null);
                            }}
                            className="instrument-input w-full h-9 px-3 text-xs font-mono text-signal-warn placeholder:text-dim uppercase disabled:opacity-50"
                        />
                        {targetBeacon && (
                            <p className="mt-1 font-mono text-[10px] text-muted-foreground truncate">
                                {targetBeacon.ssid || "<hidden SSID>"} · {targetBeacon.frequency_mhz} MHz ·{" "}
                                {targetBeacon.rssi} dBm · {targetBeacon.security || "Unknown"}
                                {targetBeacon.wps ? " · WPS" : ""}
                            </p>
                        )}

                        {discoveredList.length > 0 && (
                            <button
                                ref={quickSelectBtnRef}
                                type="button"
                                aria-haspopup="listbox"
                                aria-expanded={quickSelectOpen}
                                onClick={() => setQuickSelectOpen((v) => !v)}
                                className="instrument-input mt-2 w-full h-9 px-3 text-xs font-mono flex items-center justify-between gap-2 cursor-pointer"
                            >
                                <span className="truncate text-muted-foreground">
                                    Quick Select — {discoveredList.length} discovered AP
                                    {discoveredList.length === 1 ? "" : "s"}…
                                </span>
                                <ChevronDown
                                    className={cn(
                                        "w-3.5 h-3.5 shrink-0 text-muted-foreground transition-transform",
                                        quickSelectOpen && "rotate-180"
                                    )}
                                />
                            </button>
                        )}
                    </div>

                    {/* Protocol / WPS detection override for attack planning */}
                    <div className="grid grid-cols-2 gap-2">
                        <div>
                            <label
                                htmlFor="audit-protocol-override"
                                className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                            >
                                Target Protocol
                            </label>
                            <select
                                id="audit-protocol-override"
                                value={protocolOverride}
                                disabled={busy}
                                onChange={(e) =>
                                    setProtocolOverride(
                                        e.target.value as "" | "WEP" | "WPA2" | "WPA3"
                                    )
                                }
                                className="instrument-input w-full h-9 px-2.5 text-xs font-mono cursor-pointer disabled:opacity-50"
                            >
                                <option value="" className="bg-surface-1">
                                    Auto{targetBeacon?.security ? ` — ${targetBeacon.security}` : " (detect)"}
                                </option>
                                <option value="WEP" className="bg-surface-1">
                                    Force WEP
                                </option>
                                <option value="WPA2" className="bg-surface-1">
                                    Force WPA/WPA2
                                </option>
                                <option value="WPA3" className="bg-surface-1">
                                    Force WPA3
                                </option>
                            </select>
                        </div>
                        <div>
                            <label
                                htmlFor="audit-wps-override"
                                className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5"
                            >
                                WPS
                            </label>
                            <select
                                id="audit-wps-override"
                                value={wpsOverride}
                                disabled={busy}
                                onChange={(e) =>
                                    setWpsOverride(
                                        e.target.value as "auto" | "yes" | "no"
                                    )
                                }
                                className="instrument-input w-full h-9 px-2.5 text-xs font-mono cursor-pointer disabled:opacity-50"
                            >
                                <option value="auto" className="bg-surface-1">
                                    Auto{targetBeacon?.wps ? " — detected" : " — none"}
                                </option>
                                <option value="yes" className="bg-surface-1">
                                    WPS enabled
                                </option>
                                <option value="no" className="bg-surface-1">
                                    No WPS
                                </option>
                            </select>
                        </div>
                    </div>

                    {/* Observed Clients for Target */}
                    {displayClients.length > 0 && (
                        <div>
                            <span className="block text-[11px] font-mono uppercase tracking-wider text-muted-foreground mb-1.5">
                                Target Clients ({displayClients.length}) — Deauth Targets
                            </span>
                            <div className="flex flex-wrap gap-1 max-h-20 overflow-y-auto">
                                {displayClients.slice(0, 12).map((client) => (
                                    <span
                                        key={client}
                                        className="px-1.5 py-0.5 rounded bg-surface-0 border border-border font-mono text-[10px] text-muted-foreground"
                                    >
                                        {client}
                                    </span>
                                ))}
                                {displayClients.length > 12 && (
                                    <span className="px-1.5 py-0.5 font-mono text-[10px] text-dim">
                                        +{displayClients.length - 12} more
                                    </span>
                                )}
                            </div>
                        </div>
                    )}

                    {/* Deauth Count */}
                    <div>
                        <div className="flex items-center justify-between mb-1.5">
                            <label
                                htmlFor="audit-deauth-count"
                                className="text-[11px] font-mono uppercase tracking-wider text-muted-foreground"
                            >
                                Deauth Burst Frames
                            </label>
                            <span className="font-mono text-xs text-foreground num-tabular">
                                {deauthCount}
                            </span>
                        </div>
                        <input
                            id="audit-deauth-count"
                            type="range"
                            min={1}
                            max={25}
                            value={deauthCount}
                            disabled={busy}
                            onChange={(e) => setDeauthCount(Number(e.target.value))}
                            className="w-full accent-signal-warn cursor-pointer disabled:opacity-50"
                        />
                        <div className="flex justify-between font-mono text-[10px] text-dim mt-0.5">
                            <span>1</span>
                            <span>10</span>
                            <span>25</span>
                        </div>
                    </div>

                    {/* Auto-crack toggle (also mirrored in Loot Chest settings) */}
                    <div
                        className={cn(
                            "rounded-md border p-2.5 flex items-center justify-between gap-2",
                            autoCrack
                                ? "border-signal-warn/40 bg-signal-warn/5"
                                : "border-border bg-surface-0"
                        )}
                    >
                        <label
                            htmlFor="audit-auto-crack-primary"
                            className="flex items-start gap-2 cursor-pointer min-w-0"
                        >
                            <input
                                id="audit-auto-crack-primary"
                                type="checkbox"
                                checked={autoCrack}
                                onChange={(e) => setAutoCrack(e.target.checked)}
                                className="mt-0.5 accent-signal-warn cursor-pointer shrink-0"
                            />
                            <span className="min-w-0">
                                <span className="block font-mono text-[11px] text-foreground">
                                    Auto-crack after capture
                                </span>
                                <span className="block font-mono text-[10px] text-dim leading-snug">
                                    {autoCrack
                                        ? "On — hashcat starts automatically when a handshake is captured"
                                        : "Off — capture only; crack manually from Loot Chest"}
                                </span>
                            </span>
                        </label>
                        <span
                            className={cn(
                                "shrink-0 font-mono text-[10px] px-1.5 py-0.5 rounded border",
                                autoCrack
                                    ? "bg-signal-warn/15 border-signal-warn/40 text-signal-warn"
                                    : "bg-surface-2 border-border text-muted-foreground"
                            )}
                        >
                            {autoCrack ? "ON" : "OFF"}
                        </span>
                    </div>

                    {/* Attack Selection (Wifite playbook) */}
                    <div className="border-t border-border pt-3">
                        <AttackMatrix
                            catalog={attackCatalog}
                            modes={attackModes}
                            onModeChange={handleAttackModeChange}
                            autoSelect={autoSelect}
                            onAutoSelectChange={setAutoSelect}
                            plan={plan}
                            planLoading={planLoading}
                            disabled={busy}
                            onPreset={handleAttackPreset}
                        />
                    </div>

                    {/* Run automated audit */}
                    <div className="grid grid-cols-[1fr_auto] gap-2">
                        <button
                            type="button"
                            onClick={() => void handleRunAutomation()}
                            disabled={
                                busy ||
                                !targetBssid.trim() ||
                                !plan ||
                                plan.attacks.length === 0
                            }
                            className="h-10 rounded-md bg-signal-warn text-surface-0 font-semibold text-xs tracking-wide hover:brightness-110 transition-all flex items-center justify-center gap-2 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                            {isAutomationRunning ? (
                                <Loader2 className="w-4 h-4 animate-spin" />
                            ) : (
                                <Play className="w-4 h-4" />
                            )}
                            {isAutomationRunning
                                ? `Running ${automationStatus?.attack_name ?? "automated audit"}…`
                                : `Run Automated Audit${
                                      plan && plan.attacks.length > 0
                                          ? ` (${plan.attacks.length})`
                                          : ""
                                  }`}
                        </button>
                        <button
                            type="button"
                            onClick={() => void handleStopAutomation()}
                            disabled={!isAutomationRunning}
                            className="h-10 px-3 rounded-md bg-danger/12 border border-danger/40 text-danger hover:bg-danger hover:text-danger-foreground transition-colors font-mono text-[11px] flex items-center justify-center gap-1.5 cursor-pointer disabled:opacity-35 disabled:cursor-not-allowed"
                        >
                            <Square className="w-3 h-3 fill-current" />
                            Stop
                        </button>
                    </div>

                    {/* Attack tuning */}
                    <div className="rounded-md border border-border bg-surface-0">
                        <button
                            type="button"
                            onClick={() => setShowTuning((v) => !v)}
                            className="w-full px-2.5 py-2 flex items-center justify-between gap-2 text-left cursor-pointer hover:bg-surface-2/40 transition-colors rounded-md"
                        >
                            <span className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground flex items-center gap-1.5">
                                <ShieldCheck className="w-3.5 h-3.5 text-signal-warn" />
                                Attack Tuning
                            </span>
                            <ChevronDown
                                className={cn(
                                    "w-3.5 h-3.5 text-muted-foreground transition-transform",
                                    showTuning && "rotate-180"
                                )}
                            />
                        </button>
                        {showTuning && (
                            <div className="px-2.5 pb-2.5 space-y-2.5 border-t border-border/60 pt-2.5">
                                <div className="space-y-1.5">
                                    <span className="block font-mono text-[10px] uppercase tracking-wider text-danger font-semibold">
                                        WEP · airodump / aireplay / aircrack
                                    </span>
                                    <div className="grid grid-cols-3 gap-2">
                                        <div>
                                            <label
                                                htmlFor="tune-wep-pps"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                PPS (-x)
                                            </label>
                                            <input
                                                id="tune-wep-pps"
                                                type="number"
                                                min={1}
                                                max={2000}
                                                value={wepPps}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWepPps(
                                                        Math.max(
                                                            1,
                                                            Math.min(
                                                                2000,
                                                                Number(e.target.value) || 600
                                                            )
                                                        )
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono num-tabular disabled:opacity-50"
                                            />
                                        </div>
                                        <div>
                                            <label
                                                htmlFor="tune-wep-ivs"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                IV threshold
                                            </label>
                                            <input
                                                id="tune-wep-ivs"
                                                type="number"
                                                min={500}
                                                max={1000000}
                                                step={500}
                                                value={wepIvThreshold}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWepIvThreshold(
                                                        Math.max(
                                                            500,
                                                            Math.min(
                                                                1000000,
                                                                Number(e.target.value) || 10000
                                                            )
                                                        )
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono num-tabular disabled:opacity-50"
                                            />
                                        </div>
                                        <div>
                                            <label
                                                htmlFor="tune-wep-timeout"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                Timeout (s)
                                            </label>
                                            <input
                                                id="tune-wep-timeout"
                                                type="number"
                                                min={10}
                                                max={7200}
                                                value={wepTimeoutSecs}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWepTimeoutSecs(
                                                        Math.max(
                                                            10,
                                                            Math.min(
                                                                7200,
                                                                Number(e.target.value) || 600
                                                            )
                                                        )
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono num-tabular disabled:opacity-50"
                                            />
                                        </div>
                                    </div>
                                    <p className="font-mono text-[9px] text-dim leading-snug">
                                        Aircrack-ng runs automatically at the IV threshold;
                                        any IVs collected are saved to the captures folder
                                        for offline cracking.
                                    </p>
                                </div>
                                <div className="space-y-1.5 pt-1 border-t border-border/50">
                                    <span className="block font-mono text-[10px] uppercase tracking-wider text-primary font-semibold">
                                        WPS · reaver / bully
                                    </span>
                                    <div className="grid grid-cols-3 gap-2 items-end">
                                        <div>
                                            <label
                                                htmlFor="tune-wps-tool"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                Tool
                                            </label>
                                            <select
                                                id="tune-wps-tool"
                                                value={wpsTool}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWpsTool(
                                                        e.target.value as
                                                            | "auto"
                                                            | "reaver"
                                                            | "bully"
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono cursor-pointer disabled:opacity-50"
                                            >
                                                <option value="auto" className="bg-surface-1">
                                                    Auto
                                                </option>
                                                <option value="reaver" className="bg-surface-1">
                                                    Reaver
                                                </option>
                                                <option value="bully" className="bg-surface-1">
                                                    Bully
                                                </option>
                                            </select>
                                        </div>
                                        <div>
                                            <label
                                                htmlFor="tune-wps-pixie"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                Pixie timeout (s)
                                            </label>
                                            <input
                                                id="tune-wps-pixie"
                                                type="number"
                                                min={10}
                                                max={3600}
                                                value={wpsPixieTimeoutSecs}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWpsPixieTimeoutSecs(
                                                        Math.max(
                                                            10,
                                                            Math.min(
                                                                3600,
                                                                Number(e.target.value) || 300
                                                            )
                                                        )
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono num-tabular disabled:opacity-50"
                                            />
                                        </div>
                                        <label className="inline-flex items-center gap-1.5 h-7 font-mono text-[10px] text-muted-foreground cursor-pointer">
                                            <input
                                                type="checkbox"
                                                checked={wpsIgnoreLocks}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWpsIgnoreLocks(e.target.checked)
                                                }
                                                className="accent-signal-warn cursor-pointer"
                                            />
                                            Ignore locks
                                        </label>
                                    </div>
                                    <p className="font-mono text-[9px] text-dim leading-snug">
                                        If Pixie Dust fails, the plan falls back to online PIN
                                        brute-force automatically unless it is excluded.
                                    </p>
                                </div>
                                <div className="space-y-1.5 pt-1 border-t border-border/50">
                                    <span className="block font-mono text-[10px] uppercase tracking-wider text-signal-warn font-semibold">
                                        WPA · hcxdumptool / native + hashcat
                                    </span>
                                    <div className="grid grid-cols-3 gap-2 items-end">
                                        <div>
                                            <label
                                                htmlFor="tune-wpa-timeout"
                                                className="block font-mono text-[9px] text-dim mb-1"
                                            >
                                                Budget / attack (s)
                                            </label>
                                            <input
                                                id="tune-wpa-timeout"
                                                type="number"
                                                min={10}
                                                max={3600}
                                                value={wpaTimeoutSecs}
                                                disabled={busy}
                                                onChange={(e) =>
                                                    setWpaTimeoutSecs(
                                                        Math.max(
                                                            10,
                                                            Math.min(
                                                                3600,
                                                                Number(e.target.value) || 120
                                                            )
                                                        )
                                                    )
                                                }
                                                className="instrument-input w-full h-7 px-2 text-[10px] font-mono num-tabular disabled:opacity-50"
                                            />
                                        </div>
                                        <p className="col-span-2 font-mono text-[9px] text-dim leading-snug">
                                            PMKID/4-way handshake retry deauth in cycles up to
                                            this budget, then the plan moves to the next
                                            attack.
                                        </p>
                                    </div>
                                </div>
                            </div>
                        )}
                    </div>

                    <div className="border-t border-border pt-3">
                        <h3 className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground flex items-center gap-1.5">
                            <Zap className="w-3.5 h-3.5 text-signal-warn" />
                            Manual WPA Capture
                        </h3>
                    </div>

                    {/* Action Buttons */}
                    <div className="pt-0 space-y-2.5">
                        <button
                            type="button"
                            onClick={() => void handleOneClickCapture()}
                            disabled={busy || !targetBssid.trim()}
                            className="w-full h-10 rounded-md bg-signal-warn text-surface-0 font-semibold text-xs tracking-wide hover:brightness-110 transition-all flex items-center justify-center gap-2 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                            {isEapolCapturing ? (
                                <Loader2 className="w-4 h-4 animate-spin" />
                            ) : (
                                <Zap className="w-4 h-4" />
                            )}
                            {isEapolCapturing
                                ? "Auto-Capturing (Deauth ↔ Listen)…"
                                : "1-Click Handshake Capture (retry loop)"}
                        </button>

                        <button
                            type="button"
                            onClick={() => void handlePassiveListen()}
                            disabled={busy || !interfaceName.trim()}
                            className="w-full h-9 rounded-md bg-surface-2 border border-border-strong text-foreground hover:bg-surface-3 transition-colors font-mono text-[11px] flex items-center justify-center gap-1.5 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                        >
                            {isEapolCapturing ? (
                                <Loader2 className="w-3.5 h-3.5 animate-spin" />
                            ) : (
                                <Radio className="w-3.5 h-3.5" />
                            )}
                            Passive Listen (No Deauth)
                        </button>

                        <div className="grid grid-cols-2 gap-2">
                            <button
                                type="button"
                                onClick={() => void handleDeauthOnly()}
                                disabled={busy || !targetBssid.trim()}
                                className="h-9 rounded-md bg-danger/12 border border-danger/40 text-danger hover:bg-danger hover:text-danger-foreground transition-colors font-mono text-[11px] flex items-center justify-center gap-1.5 cursor-pointer disabled:opacity-55 disabled:cursor-not-allowed"
                            >
                                {isSendingDeauth ? (
                                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                                ) : (
                                    <Send className="w-3.5 h-3.5" />
                                )}
                                Deauth Only
                            </button>
                            <button
                                type="button"
                                onClick={() => void handleStopCapture()}
                                disabled={!isEapolCapturing}
                                className="h-9 rounded-md bg-surface-2 border border-border-strong text-foreground hover:bg-surface-3 transition-colors font-mono text-[11px] flex items-center justify-center gap-1.5 cursor-pointer disabled:opacity-35 disabled:cursor-not-allowed"
                            >
                                <Square className="w-3 h-3 fill-current" />
                                Stop
                            </button>
                        </div>

                        <button
                            type="button"
                            onClick={() => void openLootChest()}
                            className="w-full h-9 rounded-md bg-primary/10 border border-primary/40 text-primary hover:bg-primary hover:text-primary-foreground transition-colors font-mono text-[11px] flex items-center justify-center gap-1.5 cursor-pointer"
                        >
                            <KeyRound className="w-3.5 h-3.5" />
                            {autoCrack ? "Open Loot Chest & Auto-Crack" : "Open Loot Chest"}
                        </button>
                    </div>
                </div>

                {/* RIGHT: Automated audit status + Loot Chest */}
                <div className="lg:col-span-7 xl:col-span-8 flex flex-col gap-3 min-h-0">
                    {automationStatus && (() => {
                        const runningAuto = isAutomationRunning;
                        const autoSuccess =
                            automationStatus.phase === "complete" &&
                            automationStatus.success === true;
                        const autoFailed =
                            automationStatus.phase === "complete" &&
                            automationStatus.success === false;
                        const autoStopped = automationStatus.phase === "stopped";
                        const autoErr = automationStatus.phase === "error";
                        const overallPct = Math.round(
                            Math.max(
                                0,
                                Math.min(1, automationStatus.overall_progress ?? 0)
                            ) * 100
                        );
                        return (
                            <div className="panel p-3 shrink-0 space-y-2.5 max-h-[260px] overflow-y-auto">
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                    <div className="flex items-center gap-2 min-w-0 flex-wrap">
                                        {runningAuto ? (
                                            <Loader2 className="w-4 h-4 text-signal-warn animate-spin shrink-0" />
                                        ) : autoSuccess ? (
                                            <CheckCircle2 className="w-4 h-4 text-signal-good shrink-0" />
                                        ) : autoErr || autoFailed ? (
                                            <AlertTriangle className="w-4 h-4 text-danger shrink-0" />
                                        ) : (
                                            <Square className="w-3.5 h-3.5 text-muted-foreground shrink-0" />
                                        )}
                                        <span className="font-mono text-[11px] uppercase tracking-wider text-foreground font-semibold">
                                            Automated Audit
                                        </span>
                                        {automationStatus.attack_name && (
                                            <span className="font-mono text-[10px] px-1.5 py-0.5 rounded bg-signal-warn/12 border border-signal-warn/35 text-signal-warn truncate max-w-[220px]">
                                                {automationStatus.attack_index &&
                                                automationStatus.attack_total
                                                    ? `${automationStatus.attack_index}/${automationStatus.attack_total} · `
                                                    : ""}
                                                {automationStatus.attack_name}
                                            </span>
                                        )}
                                        {automationStatus.phase && (
                                            <span
                                                className={cn(
                                                    "font-mono text-[9px] px-1.5 py-0.5 rounded border",
                                                    autoSuccess
                                                        ? "bg-signal-good/15 border-signal-good/40 text-signal-good"
                                                        : autoErr || autoFailed
                                                          ? "bg-danger/15 border-danger/40 text-danger"
                                                          : autoStopped
                                                            ? "bg-surface-2 border-border text-muted-foreground"
                                                            : "bg-signal-warn/15 border-signal-warn/40 text-signal-warn"
                                                )}
                                            >
                                                {automationStatus.phase}
                                            </span>
                                        )}
                                    </div>
                                    <span className="font-mono text-[10px] text-muted-foreground num-tabular">
                                        {overallPct}%
                                    </span>
                                </div>

                                <div className="h-1.5 rounded-full bg-surface-3 overflow-hidden">
                                    <div
                                        className={cn(
                                            "h-full rounded-full transition-all duration-500",
                                            autoSuccess
                                                ? "bg-signal-good"
                                                : autoErr || autoFailed
                                                  ? "bg-danger"
                                                  : autoStopped
                                                    ? "bg-muted-foreground"
                                                    : "bg-signal-warn"
                                        )}
                                        style={{
                                            width: `${Math.max(2, overallPct)}%`,
                                        }}
                                    />
                                </div>

                                <p className="font-mono text-[11px] text-foreground leading-relaxed break-words">
                                    {automationStatus.message}
                                </p>

                                <div className="flex flex-wrap items-center gap-1.5 font-mono text-[10px]">
                                    {automationStatus.bssid && (
                                        <span className="px-1.5 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground">
                                            {automationStatus.bssid}
                                        </span>
                                    )}
                                    {automationStatus.attempt !== null &&
                                        automationStatus.attempt !== undefined &&
                                        automationStatus.attempt > 0 && (
                                            <span className="px-1.5 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground">
                                                Attempt #{automationStatus.attempt}
                                            </span>
                                        )}
                                    {automationStatus.ivs !== null &&
                                        automationStatus.ivs !== undefined && (
                                            <span className="px-1.5 py-0.5 rounded bg-danger/10 border border-danger/35 text-danger num-tabular">
                                                {automationStatus.ivs} IVs
                                            </span>
                                        )}
                                    {[1, 2, 3, 4].map((m) => {
                                        const seen = (
                                            automationStatus.messages_seen ?? []
                                        ).includes(m);
                                        return seen ? (
                                            <span
                                                key={m}
                                                className="px-1.5 py-0.5 rounded bg-signal-good/15 border border-signal-good/45 text-signal-good"
                                            >
                                                M{m}
                                            </span>
                                        ) : null;
                                    })}
                                    {automationStatus.pmkid && (
                                        <span className="px-1.5 py-0.5 rounded bg-primary/15 border border-primary/40 text-primary">
                                            PMKID {automationStatus.pmkid.slice(0, 12)}…
                                        </span>
                                    )}
                                    {automationStatus.key_hex && (
                                        <span className="px-1.5 py-0.5 rounded bg-signal-good/15 border border-signal-good/45 text-signal-good">
                                            KEY {automationStatus.key_hex}
                                        </span>
                                    )}
                                    {automationStatus.pin && (
                                        <span className="px-1.5 py-0.5 rounded bg-signal-good/15 border border-signal-good/45 text-signal-good">
                                            PIN {automationStatus.pin}
                                        </span>
                                    )}
                                    {automationStatus.psk && (
                                        <span className="px-1.5 py-0.5 rounded bg-signal-good/15 border border-signal-good/45 text-signal-good">
                                            PSK {automationStatus.psk}
                                        </span>
                                    )}
                                </div>

                                {automationResults.length > 0 && (
                                    <div className="space-y-1.5 border-t border-border/60 pt-2">
                                        {automationResults.map((res, idx) => (
                                            <div
                                                key={`${res.attack_id}-${idx}`}
                                                className={cn(
                                                    "rounded border px-2 py-1.5 space-y-1",
                                                    res.success
                                                        ? "border-signal-good/35 bg-signal-good/5"
                                                        : "border-border bg-surface-0/60"
                                                )}
                                            >
                                                <div className="flex items-start gap-1.5 font-mono text-[10px]">
                                                    {res.success ? (
                                                        <CheckCircle2 className="w-3.5 h-3.5 text-signal-good shrink-0 mt-px" />
                                                    ) : (
                                                        <AlertTriangle className="w-3.5 h-3.5 text-muted-foreground shrink-0 mt-px" />
                                                    )}
                                                    <span
                                                        className={cn(
                                                            "font-semibold shrink-0",
                                                            res.success
                                                                ? "text-signal-good"
                                                                : "text-muted-foreground"
                                                        )}
                                                    >
                                                        {res.attack_name}
                                                    </span>
                                                    <span className="text-foreground/90 break-words flex-1">
                                                        {res.message}
                                                    </span>
                                                </div>
                                                {(res.key_hex ||
                                                    res.key_ascii ||
                                                    res.wps_pin ||
                                                    res.wps_psk ||
                                                    res.ivs_path ||
                                                    res.hash_file) && (
                                                    <div className="flex flex-wrap items-center gap-1.5 pl-5 font-mono text-[10px]">
                                                        {res.key_hex && (
                                                            <button
                                                                type="button"
                                                                onClick={() =>
                                                                    copyPath(
                                                                        res.key_hex ?? ""
                                                                    )
                                                                }
                                                                className="px-1.5 py-0.5 rounded bg-signal-good/12 border border-signal-good/40 text-signal-good inline-flex items-center gap-1 cursor-pointer hover:bg-signal-good/20"
                                                            >
                                                                {res.key_ascii
                                                                    ? `${res.key_ascii} · `
                                                                    : ""}
                                                                {res.key_hex}
                                                                {copiedPath ===
                                                                res.key_hex ? (
                                                                    <Check className="w-2.5 h-2.5" />
                                                                ) : (
                                                                    <Copy className="w-2.5 h-2.5" />
                                                                )}
                                                            </button>
                                                        )}
                                                        {res.wps_pin && (
                                                            <button
                                                                type="button"
                                                                onClick={() =>
                                                                    copyPath(
                                                                        res.wps_pin ?? ""
                                                                    )
                                                                }
                                                                className="px-1.5 py-0.5 rounded bg-signal-good/12 border border-signal-good/40 text-signal-good inline-flex items-center gap-1 cursor-pointer hover:bg-signal-good/20"
                                                            >
                                                                PIN {res.wps_pin}
                                                                {copiedPath ===
                                                                res.wps_pin ? (
                                                                    <Check className="w-2.5 h-2.5" />
                                                                ) : (
                                                                    <Copy className="w-2.5 h-2.5" />
                                                                )}
                                                            </button>
                                                        )}
                                                        {res.wps_psk && (
                                                            <button
                                                                type="button"
                                                                onClick={() =>
                                                                    copyPath(
                                                                        res.wps_psk ?? ""
                                                                    )
                                                                }
                                                                className="px-1.5 py-0.5 rounded bg-signal-good/12 border border-signal-good/40 text-signal-good inline-flex items-center gap-1 cursor-pointer hover:bg-signal-good/20"
                                                            >
                                                                PSK {res.wps_psk}
                                                                {copiedPath ===
                                                                res.wps_psk ? (
                                                                    <Check className="w-2.5 h-2.5" />
                                                                ) : (
                                                                    <Copy className="w-2.5 h-2.5" />
                                                                )}
                                                            </button>
                                                        )}
                                                        {res.ivs_count !== null &&
                                                            res.ivs_count !==
                                                                undefined &&
                                                            res.ivs_count > 0 && (
                                                                <span className="px-1.5 py-0.5 rounded bg-danger/10 border border-danger/35 text-danger num-tabular">
                                                                    {res.ivs_count} IVs
                                                                </span>
                                                            )}
                                                        {res.ivs_path && (
                                                            <button
                                                                type="button"
                                                                onClick={() =>
                                                                    copyPath(
                                                                        res.ivs_path ?? ""
                                                                    )
                                                                }
                                                                title={res.ivs_path}
                                                                className="px-1.5 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground hover:text-foreground inline-flex items-center gap-1 cursor-pointer truncate max-w-[260px]"
                                                            >
                                                                IVs: {res.ivs_path}
                                                                {copiedPath ===
                                                                res.ivs_path ? (
                                                                    <Check className="w-2.5 h-2.5 shrink-0" />
                                                                ) : (
                                                                    <Copy className="w-2.5 h-2.5 shrink-0" />
                                                                )}
                                                            </button>
                                                        )}
                                                        {res.hash_file && (
                                                            <button
                                                                type="button"
                                                                onClick={() =>
                                                                    copyPath(
                                                                        res.hash_file ?? ""
                                                                    )
                                                                }
                                                                title={res.hash_file}
                                                                className="px-1.5 py-0.5 rounded bg-primary/12 border border-primary/40 text-primary hover:bg-primary/20 inline-flex items-center gap-1 cursor-pointer truncate max-w-[220px]"
                                                            >
                                                                .22000: {res.hash_file}
                                                                {copiedPath ===
                                                                res.hash_file ? (
                                                                    <Check className="w-2.5 h-2.5 shrink-0" />
                                                                ) : (
                                                                    <Copy className="w-2.5 h-2.5 shrink-0" />
                                                                )}
                                                            </button>
                                                        )}
                                                    </div>
                                                )}
                                            </div>
                                        ))}
                                    </div>
                                )}
                            </div>
                        );
                    })()}

                    <div
                        ref={lootPanelRef}
                        className="panel flex-1 min-h-[280px] flex flex-col overflow-hidden"
                    >
                    <div className="px-4 py-3 border-b border-border flex flex-wrap items-center justify-between gap-2">
                        <div className="flex items-center gap-2">
                            <KeyRound className="w-4 h-4 text-primary" />
                            <h2 className="font-mono text-xs uppercase tracking-wider text-foreground font-semibold">
                                Loot Chest
                            </h2>
                            <span className="font-mono text-[10px] px-2 py-0.5 rounded bg-surface-0 border border-border text-muted-foreground num-tabular">
                                {pcapFiles.length} capture{pcapFiles.length === 1 ? "" : "s"}
                            </span>
                            {pcapFiles.some((p) => p.cracked_file) && (
                                <span className="font-mono text-[10px] px-2 py-0.5 rounded bg-signal-good/15 border border-signal-good/40 text-signal-good">
                                    {pcapFiles.filter((p) => p.cracked_file).length} cracked
                                </span>
                            )}
                        </div>
                        <div className="flex items-center gap-1.5">
                            <button
                                type="button"
                                onClick={() => {
                                    void loadCapturedPcaps();
                                    void loadCrackEnvironment();
                                }}
                                disabled={loadingLoot}
                                className="h-7 px-2.5 rounded bg-surface-2 hover:bg-surface-3 border border-border text-muted-foreground hover:text-foreground text-[11px] font-mono inline-flex items-center gap-1.5 cursor-pointer disabled:opacity-50"
                            >
                                <RefreshCw
                                    className={cn(
                                        "w-3 h-3",
                                        (loadingLoot || loadingCrackEnv) && "animate-spin"
                                    )}
                                />
                                Refresh
                            </button>
                        </div>
                    </div>

                    <div className="flex-1 min-h-0 overflow-y-auto">
                        {/* Hashcat automation panel */}
                        <div className="border-b border-border bg-surface-0/40">
                            <button
                                type="button"
                                onClick={() => setShowLootSettings((v) => !v)}
                                className="w-full px-4 py-2.5 flex items-center justify-between gap-2 text-left cursor-pointer hover:bg-surface-2/40 transition-colors"
                            >
                                <div className="flex items-center gap-2 font-mono text-[11px] uppercase tracking-wider text-muted-foreground">
                                    <Rocket className="w-3.5 h-3.5 text-signal-warn" />
                                    Post-Processing · Hashcat Mode 22000 Automation
                                    {hashcat && (
                                        <span
                                            className={cn(
                                                "px-1.5 py-0.5 rounded border text-[10px] normal-case tracking-normal",
                                                hashcat.phase === "cracked"
                                                    ? "bg-signal-good/15 border-signal-good/40 text-signal-good"
                                                    : hashcat.phase === "running" ||
                                                        hashcat.phase === "starting"
                                                      ? "bg-signal-warn/15 border-signal-warn/40 text-signal-warn"
                                                      : hashcat.phase === "error"
                                                        ? "bg-danger/15 border-danger/40 text-danger"
                                                        : "bg-surface-2 border-border text-muted-foreground"
                                            )}
                                        >
                                            {hashcat.phase}
                                        </span>
                                    )}
                                </div>
                                <ChevronDown
                                    className={cn(
                                        "w-3.5 h-3.5 text-muted-foreground transition-transform",
                                        showLootSettings && "rotate-180"
                                    )}
                                />
                            </button>

                            {showLootSettings && (
                                <div className="px-4 pb-3 space-y-3">
                                    {/* GPU / devices */}
                                    <div className="rounded-md border border-border bg-surface-0 p-2.5">
                                        <div className="flex items-center justify-between gap-2 mb-1.5">
                                            <span className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground flex items-center gap-1.5">
                                                <Cpu className="w-3 h-3" />
                                                Cracking Hardware
                                            </span>
                                            <span className="font-mono text-[10px] text-dim">
                                                {crackEnv?.hashcat_version
                                                    ? `hashcat ${crackEnv.hashcat_version}`
                                                    : hashcatAvailable
                                                      ? "hashcat ready"
                                                      : "hashcat not installed"}
                                            </span>
                                        </div>
                                        {sortedDevices.length > 0 ? (
                                            <div className="space-y-1">
                                                {sortedDevices.map((dev, idx) => (
                                                    <div
                                                        key={`${dev.name}-${idx}`}
                                                        className={cn(
                                                            "flex items-center justify-between gap-2 rounded px-2 py-1.5 font-mono text-[11px]",
                                                            dev.is_gpu
                                                                ? "bg-signal-good/10 border border-signal-good/30"
                                                                : "bg-surface-1 border border-border"
                                                        )}
                                                    >
                                                        <span className="flex items-center gap-1.5 min-w-0">
                                                            {dev.is_gpu ? (
                                                                <Rocket className="w-3 h-3 text-signal-good shrink-0" />
                                                            ) : (
                                                                <Cpu className="w-3 h-3 text-muted-foreground shrink-0" />
                                                            )}
                                                            <span className="truncate text-foreground">
                                                                {dev.name}
                                                            </span>
                                                        </span>
                                                        <span className="shrink-0 text-[10px] text-muted-foreground">
                                                            {dev.kind}
                                                            {dev.memory_mb
                                                                ? ` · ${(dev.memory_mb / 1024).toFixed(1)} GB`
                                                                : ""}
                                                        </span>
                                                    </div>
                                                ))}
                                            </div>
                                        ) : (
                                            <p className="font-mono text-[10px] text-dim">
                                                {loadingCrackEnv
                                                    ? "Probing hashcat devices…"
                                                    : hashcatAvailable
                                                      ? "No compute devices reported by hashcat -I."
                                                      : "Install hashcat to enable GPU/CPU automation."}
                                            </p>
                                        )}
                                        {crackEnv?.nvrtc_lib_dir && (
                                            <p
                                                className="mt-1.5 font-mono text-[10px] text-dim truncate"
                                                title={crackEnv.nvrtc_lib_dir}
                                            >
                                                CUDA NVRTC: {crackEnv.nvrtc_lib_dir}
                                            </p>
                                        )}
                                        {crackEnv &&
                                            !crackEnv.has_gpu &&
                                            (crackEnv.gpu_hint ? (
                                                <p className="mt-1.5 font-mono text-[10px] text-signal-warn leading-relaxed">
                                                    {crackEnv.gpu_hint}
                                                </p>
                                            ) : crackEnv.devices.length > 0 ? (
                                                <p className="mt-1.5 font-mono text-[10px] text-signal-warn">
                                                    No GPU backend detected — hashcat will run on
                                                    CPU. Check NVIDIA/CUDA/OpenCL drivers to unleash
                                                    your RTX 4090.
                                                </p>
                                            ) : null)}
                                    </div>

                                    {/* Attack mode + mask/rule options */}
                                    <div className="rounded-md border border-border bg-surface-0 p-2.5 space-y-2.5">
                                        <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
                                            <div className="space-y-1.5">
                                                <label
                                                    htmlFor="loot-attack-mode"
                                                    className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground"
                                                >
                                                    Attack Mode -a
                                                </label>
                                                <select
                                                    id="loot-attack-mode"
                                                    value={attackMode}
                                                    onChange={(e) =>
                                                        setAttackMode(
                                                            e.target.value as HashcatAttackMode
                                                        )
                                                    }
                                                    className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono cursor-pointer"
                                                >
                                                    <option value="wordlist" className="bg-surface-1">
                                                        Wordlist / straight (-a 0)
                                                    </option>
                                                    <option value="mask" className="bg-surface-1">
                                                        Brute-force mask (-a 3)
                                                    </option>
                                                    <option
                                                        value="hybrid_wordlist_mask"
                                                        className="bg-surface-1"
                                                    >
                                                        Hybrid: wordlist + mask (-a 6)
                                                    </option>
                                                    <option
                                                        value="hybrid_mask_wordlist"
                                                        className="bg-surface-1"
                                                    >
                                                        Hybrid: mask + wordlist (-a 7)
                                                    </option>
                                                </select>
                                            </div>
                                            <div className="space-y-1.5">
                                                <div className="flex items-center justify-between gap-2">
                                                    <label
                                                        htmlFor="loot-rule"
                                                        className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground"
                                                    >
                                                        Hashcat Rules -r
                                                    </label>
                                                    <span className="font-mono text-[10px] text-dim">
                                                        {(crackEnv?.rules ?? []).length} installed
                                                    </span>
                                                </div>
                                                {attackMode === "mask" ? (
                                                    <p className="font-mono text-[10px] text-dim h-8 flex items-center">
                                                        Rules mutate wordlists — not used in pure mask
                                                        mode.
                                                    </p>
                                                ) : (
                                                    <>
                                                        <select
                                                            id="loot-rule"
                                                            value={ruleFile}
                                                            onChange={(e) =>
                                                                setRuleFile(e.target.value)
                                                            }
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono cursor-pointer"
                                                        >
                                                            <option value="" className="bg-surface-1">
                                                                None — plain wordlist
                                                            </option>
                                                            {ruleOptions
                                                                .filter(
                                                                    (r) =>
                                                                        !r.label.startsWith(
                                                                            "hybrid/"
                                                                        )
                                                                )
                                                                .map((r) => (
                                                                    <option
                                                                        key={r.path}
                                                                        value={r.path}
                                                                        className="bg-surface-1"
                                                                    >
                                                                        {r.label}
                                                                    </option>
                                                                ))}
                                                            {ruleOptions.some((r) =>
                                                                r.label.startsWith("hybrid/")
                                                            ) && (
                                                                <optgroup label="Hybrid helpers">
                                                                    {ruleOptions
                                                                        .filter((r) =>
                                                                            r.label.startsWith(
                                                                                "hybrid/"
                                                                            )
                                                                        )
                                                                        .map((r) => (
                                                                            <option
                                                                                key={r.path}
                                                                                value={r.path}
                                                                                className="bg-surface-1"
                                                                            >
                                                                                {r.label}
                                                                            </option>
                                                                        ))}
                                                                </optgroup>
                                                            )}
                                                        </select>
                                                        <input
                                                            type="text"
                                                            value={customRuleFile}
                                                            onChange={(e) =>
                                                                setCustomRuleFile(e.target.value)
                                                            }
                                                            placeholder="Custom .rule path (optional override)"
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono placeholder:text-dim"
                                                        />
                                                    </>
                                                )}
                                            </div>
                                        </div>

                                        {/* Mask / charset / length controls */}
                                        {attackMode !== "wordlist" && (
                                            <div className="space-y-2 pt-2 border-t border-border/60">
                                                <div className="flex flex-wrap items-center justify-between gap-2">
                                                    <span className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                                                        Mask Charsets &amp; Length
                                                    </span>
                                                    <span className="font-mono text-[10px] text-dim">
                                                        -1 {charsetCombined || "(none)"}
                                                    </span>
                                                </div>
                                                <div className="flex flex-wrap items-center gap-2">
                                                    <label className="inline-flex items-center gap-1.5 rounded border border-border bg-surface-1 px-2 py-1 font-mono text-[10px] text-muted-foreground cursor-pointer">
                                                        <input
                                                            type="checkbox"
                                                            checked={charsetLower}
                                                            onChange={(e) =>
                                                                setCharsetLower(e.target.checked)
                                                            }
                                                            className="accent-signal-warn"
                                                        />
                                                        ?l lowercase a-z
                                                    </label>
                                                    <label className="inline-flex items-center gap-1.5 rounded border border-border bg-surface-1 px-2 py-1 font-mono text-[10px] text-muted-foreground cursor-pointer">
                                                        <input
                                                            type="checkbox"
                                                            checked={charsetUpper}
                                                            onChange={(e) =>
                                                                setCharsetUpper(e.target.checked)
                                                            }
                                                            className="accent-signal-warn"
                                                        />
                                                        ?u uppercase A-Z
                                                    </label>
                                                    <label className="inline-flex items-center gap-1.5 rounded border border-border bg-surface-1 px-2 py-1 font-mono text-[10px] text-muted-foreground cursor-pointer">
                                                        <input
                                                            type="checkbox"
                                                            checked={charsetDigits}
                                                            onChange={(e) =>
                                                                setCharsetDigits(e.target.checked)
                                                            }
                                                            className="accent-signal-warn"
                                                        />
                                                        ?d digits 0-9
                                                    </label>
                                                    <label className="inline-flex items-center gap-1.5 rounded border border-border bg-surface-1 px-2 py-1 font-mono text-[10px] text-muted-foreground cursor-pointer">
                                                        <input
                                                            type="checkbox"
                                                            checked={charsetSymbols}
                                                            onChange={(e) =>
                                                                setCharsetSymbols(
                                                                    e.target.checked
                                                                )
                                                            }
                                                            className="accent-signal-warn"
                                                        />
                                                        ?s special chars
                                                    </label>
                                                    <input
                                                        type="text"
                                                        value={customCharsetExtra}
                                                        onChange={(e) =>
                                                            setCustomCharsetExtra(e.target.value)
                                                        }
                                                        placeholder="extra chars"
                                                        className="instrument-input h-7 w-32 px-2 text-[10px] font-mono placeholder:text-dim"
                                                    />
                                                </div>
                                                <div className="grid grid-cols-2 md:grid-cols-4 gap-2">
                                                    <div>
                                                        <label
                                                            htmlFor="loot-mask-min"
                                                            className="block font-mono text-[10px] text-muted-foreground mb-1"
                                                        >
                                                            Min length
                                                        </label>
                                                        <input
                                                            id="loot-mask-min"
                                                            type="number"
                                                            min={1}
                                                            max={64}
                                                            value={maskMinLength}
                                                            onChange={(e) => {
                                                                const next = Math.max(
                                                                    1,
                                                                    Math.min(
                                                                        64,
                                                                        Number(e.target.value) ||
                                                                            1
                                                                    )
                                                                );
                                                                setMaskMinLength(next);
                                                                setMaskMaxLength((prev) =>
                                                                    Math.max(prev, next)
                                                                );
                                                            }}
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono num-tabular"
                                                        />
                                                    </div>
                                                    <div>
                                                        <label
                                                            htmlFor="loot-mask-max"
                                                            className="block font-mono text-[10px] text-muted-foreground mb-1"
                                                        >
                                                            Max length
                                                        </label>
                                                        <input
                                                            id="loot-mask-max"
                                                            type="number"
                                                            min={1}
                                                            max={64}
                                                            value={maskMaxLength}
                                                            onChange={(e) => {
                                                                const next = Math.max(
                                                                    1,
                                                                    Math.min(
                                                                        64,
                                                                        Number(e.target.value) ||
                                                                            1
                                                                    )
                                                                );
                                                                setMaskMaxLength(next);
                                                                setMaskMinLength((prev) =>
                                                                    Math.min(prev, next)
                                                                );
                                                            }}
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono num-tabular"
                                                        />
                                                    </div>
                                                    <div className="md:col-span-2">
                                                        <label
                                                            htmlFor="loot-custom-mask"
                                                            className="block font-mono text-[10px] text-muted-foreground mb-1"
                                                        >
                                                            Custom mask (overrides charsets &amp;
                                                            length)
                                                        </label>
                                                        <input
                                                            id="loot-custom-mask"
                                                            type="text"
                                                            value={customMask}
                                                            onChange={(e) =>
                                                                setCustomMask(e.target.value)
                                                            }
                                                            placeholder={hashcatOptions.mask ?? "?u?l?l?l?l?d?d?s"}
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono placeholder:text-dim"
                                                        />
                                                    </div>
                                                </div>
                                                <p className="font-mono text-[10px] text-dim leading-relaxed">
                                                    Effective mask:{" "}
                                                    <span className="text-foreground">
                                                        {hashcatOptions.mask ?? "—"}
                                                    </span>
                                                    {hashcatOptions.increment
                                                        ? ` · --increment-min ${hashcatOptions.incrementMin} --increment-max ${hashcatOptions.incrementMax}`
                                                        : ""}
                                                    . Use `?1` tokens from the combined charset
                                                    (e.g. `?u?l?l?l?d?d?s` for custom patterns).
                                                </p>
                                            </div>
                                        )}
                                    </div>

                                    {/* Wordlist + execution options */}
                                    <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
                                        <div className="space-y-1.5">
                                            {attackMode === "mask" ? (
                                                <div className="rounded-md border border-border bg-surface-0 p-2.5">
                                                    <span className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground mb-1">
                                                        Wordlist
                                                    </span>
                                                    <p className="font-mono text-[10px] text-dim leading-relaxed">
                                                        Pure mask mode (-a 3) runs entirely from the
                                                        charset and length above — no wordlist
                                                        required.
                                                    </p>
                                                </div>
                                            ) : (
                                                <>
                                                    <label
                                                        htmlFor="loot-wordlist"
                                                        className="block font-mono text-[10px] uppercase tracking-wider text-muted-foreground"
                                                    >
                                                        Wordlist{" "}
                                                        {attackMode !== "wordlist"
                                                            ? "(base candidates)"
                                                            : ""}
                                                    </label>
                                                    {crackEnv && crackEnv.wordlists.length > 0 ? (
                                                        <select
                                                            id="loot-wordlist"
                                                            value={
                                                                crackEnv.wordlists.some(
                                                                    (w) =>
                                                                        w.path === wordlist
                                                                )
                                                                    ? wordlist
                                                                    : ""
                                                            }
                                                            onChange={(e) =>
                                                                setWordlist(e.target.value)
                                                            }
                                                            className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono cursor-pointer"
                                                        >
                                                            {!crackEnv.wordlists.some(
                                                                (w) =>
                                                                    w.path === wordlist
                                                            ) && (
                                                                <option
                                                                    value=""
                                                                    className="bg-surface-1"
                                                                >
                                                                    Custom / none selected
                                                                </option>
                                                            )}
                                                            {crackEnv.wordlists.map((wl) => (
                                                                <option
                                                                    key={wl.path}
                                                                    value={wl.path}
                                                                    className="bg-surface-1"
                                                                >
                                                                    {wl.label}
                                                                    {wl.size_bytes
                                                                        ? ` (${formatBytes(wl.size_bytes)})`
                                                                        : ""}
                                                                </option>
                                                            ))}
                                                        </select>
                                                    ) : (
                                                        <p className="font-mono text-[10px] text-dim">
                                                            No wordlists auto-detected. Enter a
                                                            path below (e.g.
                                                            /usr/share/wordlists/rockyou.txt).
                                                        </p>
                                                    )}
                                                    <input
                                                        id="loot-custom-wordlist"
                                                        type="text"
                                                        value={customWordlist}
                                                        onChange={(e) =>
                                                            setCustomWordlist(e.target.value)
                                                        }
                                                        placeholder="Custom wordlist path (optional override)"
                                                        className="instrument-input w-full h-8 px-2.5 text-[11px] font-mono placeholder:text-dim"
                                                    />
                                                    {effectiveWordlist && (
                                                        <p
                                                            className="font-mono text-[10px] text-dim truncate"
                                                            title={effectiveWordlist}
                                                        >
                                                            {customWordlist.trim()
                                                                ? effectiveWordlist
                                                                : selectedWordlistOption?.path ??
                                                                  effectiveWordlist}
                                                        </p>
                                                    )}
                                                </>
                                            )}
                                        </div>
                                        <div className="space-y-2">
                                            <div className="flex flex-wrap items-center gap-3 pt-0.5">
                                                <label className="inline-flex items-center gap-1.5 font-mono text-[11px] text-muted-foreground cursor-pointer">
                                                    <input
                                                        type="checkbox"
                                                        checked={autoCrack}
                                                        onChange={(e) =>
                                                            setAutoCrack(e.target.checked)
                                                        }
                                                        className="accent-signal-warn"
                                                    />
                                                    Auto-crack after capture
                                                </label>
                                                <label className="inline-flex items-center gap-1.5 font-mono text-[11px] text-muted-foreground cursor-pointer">
                                                    <input
                                                        type="checkbox"
                                                        checked={optimizedKernel}
                                                        onChange={(e) =>
                                                            setOptimizedKernel(e.target.checked)
                                                        }
                                                        className="accent-signal-warn"
                                                    />
                                                    -O optimized kernel
                                                </label>
                                            </div>
                                            <div className="flex items-center gap-2">
                                                <label
                                                    htmlFor="loot-workload"
                                                    className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground shrink-0"
                                                >
                                                    Workload -w
                                                </label>
                                                <select
                                                    id="loot-workload"
                                                    value={workloadProfile}
                                                    onChange={(e) =>
                                                        setWorkloadProfile(Number(e.target.value))
                                                    }
                                                    className="instrument-input flex-1 h-8 px-2.5 text-[11px] font-mono cursor-pointer"
                                                >
                                                    <option value={1} className="bg-surface-1">
                                                        1 — Low (desktop responsive)
                                                    </option>
                                                    <option value={2} className="bg-surface-1">
                                                        2 — Default
                                                    </option>
                                                    <option value={3} className="bg-surface-1">
                                                        3 — High (leaves GPU free)
                                                    </option>
                                                    <option value={4} className="bg-surface-1">
                                                        4 — Nightmare (max RTX 4090)
                                                    </option>
                                                </select>
                                            </div>
                                            <p className="font-mono text-[10px] text-dim leading-relaxed">
                                                {hashcatAvailable
                                                    ? "Mode 22000 attacks extract the .22000 hash from the capture and write plaintext to <name>.cracked.txt."
                                                    : "Install hashcat (sudo apt install hashcat) to automate cracking. You can still extract .22000 hash files."}
                                            </p>
                                        </div>
                                    </div>

                                    {/* Live hashcat status */}
                                    {(hashcat || isStartingCrack) && (
                                        <div className="rounded-md border border-border bg-surface-0 p-2.5 space-y-2">
                                            <div className="flex items-center justify-between gap-2">
                                                <div className="flex items-center gap-1.5 min-w-0 font-mono text-[11px]">
                                                    {hashcatActive && !hashcat?.running ? (
                                                        <Loader2 className="w-3.5 h-3.5 text-signal-warn animate-spin shrink-0" />
                                                    ) : hashcat?.running ? (
                                                        <Loader2 className="w-3.5 h-3.5 text-signal-warn animate-spin shrink-0" />
                                                    ) : hashcat?.phase === "cracked" ? (
                                                        <Unlock className="w-3.5 h-3.5 text-signal-good shrink-0" />
                                                    ) : (
                                                        <Lock className="w-3.5 h-3.5 text-muted-foreground shrink-0" />
                                                    )}
                                                    <span className="truncate text-foreground">
                                                        {hashcat?.message ?? "Launching hashcat…"}
                                                    </span>
                                                </div>
                                                {hashcat?.running && (
                                                    <button
                                                        type="button"
                                                        onClick={() => void handleStopHashcat()}
                                                        className="shrink-0 h-7 px-2 rounded bg-danger/12 border border-danger/40 text-danger hover:bg-danger hover:text-danger-foreground transition-colors font-mono text-[10px] inline-flex items-center gap-1 cursor-pointer"
                                                    >
                                                        <Square className="w-2.5 h-2.5 fill-current" />
                                                        Stop Hashcat
                                                    </button>
                                                )}
                                            </div>

                                            <div className="h-1.5 rounded-full bg-surface-3 overflow-hidden">
                                                <div
                                                    className={cn(
                                                        "h-full rounded-full transition-all duration-500",
                                                        hashcat?.phase === "cracked"
                                                            ? "bg-signal-good"
                                                            : hashcat?.phase === "error"
                                                              ? "bg-danger"
                                                              : "bg-signal-warn"
                                                    )}
                                                    style={{
                                                        width: `${Math.max(
                                                            2,
                                                            Math.min(100, Math.round((hashcat?.progress ?? 0) * 100))
                                                        )}%`,
                                                    }}
                                                />
                                            </div>

                                            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[10px] text-muted-foreground">
                                                <span>
                                                    Progress:{" "}
                                                    <span className="text-foreground num-tabular">
                                                        {Math.round((hashcat?.progress ?? 0) * 100)}%
                                                    </span>
                                                </span>
                                                <span>
                                                    Speed:{" "}
                                                    <span className="text-foreground num-tabular">
                                                        {formatSpeed(hashcat?.speed_hps)}
                                                    </span>
                                                </span>
                                                <span className="inline-flex items-center gap-1">
                                                    <Timer className="w-3 h-3" />
                                                    ETA:{" "}
                                                    <span className="text-foreground num-tabular">
                                                        {formatDuration(hashcat?.eta_secs)}
                                                    </span>
                                                </span>
                                                <span>
                                                    Recovered:{" "}
                                                    <span className="text-foreground num-tabular">
                                                        {hashcat?.recovered ?? 0}
                                                        {hashcat?.total_hashes
                                                            ? `/${hashcat.total_hashes}`
                                                            : ""}
                                                    </span>
                                                </span>
                                            </div>

                                            {hashcat && hashcat.devices.length > 0 && (
                                                <div className="grid grid-cols-1 md:grid-cols-2 gap-1.5">
                                                    {hashcat.devices.map((d) => (
                                                        <div
                                                            key={`${d.device_id}-${d.name}`}
                                                            className="flex items-center justify-between gap-2 rounded bg-surface-1 border border-border px-2 py-1 font-mono text-[10px]"
                                                        >
                                                            <span className="truncate text-muted-foreground">
                                                                {d.name}
                                                            </span>
                                                            <span className="shrink-0 flex items-center gap-2 num-tabular">
                                                                <span className="text-foreground">
                                                                    {formatSpeed(d.speed_hps)}
                                                                </span>
                                                                {d.temp_c !== null &&
                                                                    d.temp_c !== undefined && (
                                                                        <span className="inline-flex items-center gap-0.5 text-signal-warn">
                                                                            <Thermometer className="w-2.5 h-2.5" />
                                                                            {d.temp_c}°C
                                                                        </span>
                                                                    )}
                                                                {d.util_pct !== null &&
                                                                    d.util_pct !== undefined && (
                                                                        <span className="text-muted-foreground">
                                                                            {d.util_pct}%
                                                                        </span>
                                                                    )}
                                                            </span>
                                                        </div>
                                                    ))}
                                                </div>
                                            )}

                                            {displayedCracked.length > 0 && (
                                                <div className="rounded bg-signal-good/10 border border-signal-good/40 p-2 space-y-1">
                                                    {displayedCracked.map((entry) => (
                                                        <div
                                                            key={entry.hash}
                                                            className="font-mono text-[11px] flex items-center gap-2 min-w-0"
                                                        >
                                                            <Unlock className="w-3.5 h-3.5 text-signal-good shrink-0" />
                                                            <span className="text-signal-good truncate">
                                                                {entry.plaintext}
                                                            </span>
                                                            <button
                                                                type="button"
                                                                onClick={() => copyPath(entry.plaintext)}
                                                                className="ml-auto shrink-0 p-1 rounded hover:bg-signal-good/20 text-signal-good cursor-pointer"
                                                                title="Copy password"
                                                            >
                                                                {copiedPath === entry.plaintext ? (
                                                                    <Check className="w-3 h-3" />
                                                                ) : (
                                                                    <Copy className="w-3 h-3" />
                                                                )}
                                                            </button>
                                                        </div>
                                                    ))}
                                                </div>
                                            )}
                                        </div>
                                    )}
                                </div>
                            )}
                        </div>

                        {/* Captured loot table */}
                        {pcapFiles.length === 0 ? (
                            <div className="h-full min-h-[200px] flex flex-col items-center justify-center text-center p-8">
                                <div className="w-11 h-11 rounded-xl bg-surface-2 border border-border flex items-center justify-center mb-3">
                                    {isEapolCapturing ? (
                                        <Loader2 className="w-5 h-5 text-signal-warn animate-spin" />
                                    ) : (
                                        <Radio className="w-5 h-5 text-dim" />
                                    )}
                                </div>
                                <h3 className="font-display text-sm font-semibold text-foreground">
                                    {isEapolCapturing
                                        ? "Auto-capturing WPA 4-way handshake…"
                                        : "Loot Chest is empty"}
                                </h3>
                                <p className="text-xs text-muted-foreground mt-1 max-w-sm">
                                    {isEapolCapturing
                                        ? "Capturing EAPOL with the selected engine and retrying until M1+M2 (or M2+M3) is validated. Press Stop to cancel."
                                        : "Select a target BSSID and run 1-Click Capture. Saved .pcap/.pcapng captures appear here with one-click .22000 extraction and hashcat cracking."}
                                </p>
                            </div>
                        ) : (
                            <table className="w-full text-left border-collapse text-xs">
                                <thead className="sticky top-0 z-10 bg-surface-2 border-b border-border font-mono text-[11px] uppercase tracking-wider text-muted-foreground">
                                    <tr>
                                        <th className="py-2.5 px-4 font-medium">BSSID / File</th>
                                        <th className="py-2.5 px-4 font-medium">Loot Status</th>
                                        <th className="py-2.5 px-4 font-medium text-right">Size</th>
                                        <th className="py-2.5 px-4 font-medium text-right">Actions</th>
                                    </tr>
                                </thead>
                                <tbody className="divide-y divide-border/50 font-mono">
                                    {pcapFiles.map((file) => {
                                        const isSelected = selectedLootPath === file.path;
                                        const isExtracting = busyLootPath === file.path;
                                        const isCrackingThis =
                                            hashcat?.running &&
                                            file.hash_file === hashcat.hash_file;
                                        const isCrackedRow =
                                            Boolean(file.cracked_file) ||
                                            (hashcat?.phase === "cracked" &&
                                                file.hash_file === hashcat.hash_file);
                                        return (
                                            <tr
                                                key={file.path}
                                                onClick={() => void handleSelectLoot(file)}
                                                className={cn(
                                                    "hover:bg-surface-2/60 transition-colors cursor-pointer",
                                                    isSelected && "bg-surface-2/80"
                                                )}
                                            >
                                                <td className="py-2.5 px-4">
                                                    <div className="text-signal-warn font-medium">
                                                        {file.bssid || "Handshake Capture"}
                                                    </div>
                                                    <div className="text-[11px] text-muted-foreground truncate max-w-[280px]">
                                                        {file.filename}
                                                    </div>
                                                    <div className="text-[10px] text-dim mt-0.5">
                                                        {formatModified(file.modified_ms)}
                                                    </div>
                                                </td>
                                                <td className="py-2.5 px-4">
                                                    <div className="flex flex-wrap gap-1">
                                                        {file.hash_file ? (
                                                            <span className="px-1.5 py-0.5 rounded bg-primary/12 border border-primary/40 text-primary text-[10px]">
                                                                .22000 ready
                                                            </span>
                                                        ) : hcxpcapngAvailable ? (
                                                            <span className="px-1.5 py-0.5 rounded bg-surface-2 border border-border text-muted-foreground text-[10px]">
                                                                no hash extracted
                                                            </span>
                                                        ) : (
                                                            <span className="px-1.5 py-0.5 rounded bg-surface-2 border border-border text-dim text-[10px]">
                                                                install hcxtools
                                                            </span>
                                                        )}
                                                        {isCrackingThis && (
                                                            <span className="px-1.5 py-0.5 rounded bg-signal-warn/15 border border-signal-warn/40 text-signal-warn text-[10px] inline-flex items-center gap-1">
                                                                <Loader2 className="w-2.5 h-2.5 animate-spin" />
                                                                cracking {Math.round((hashcat?.progress ?? 0) * 100)}%
                                                            </span>
                                                        )}
                                                        {isCrackedRow && (
                                                            <span className="px-1.5 py-0.5 rounded bg-signal-good/15 border border-signal-good/40 text-signal-good text-[10px] inline-flex items-center gap-1">
                                                                <Unlock className="w-2.5 h-2.5" />
                                                                cracked
                                                            </span>
                                                        )}
                                                        {hashcat?.phase === "exhausted" &&
                                                            file.hash_file === hashcat.hash_file && (
                                                                <span className="px-1.5 py-0.5 rounded bg-surface-2 border border-border text-muted-foreground text-[10px]">
                                                                    exhausted
                                                                </span>
                                                            )}
                                                    </div>
                                                </td>
                                                <td className="py-2.5 px-4 text-right text-foreground num-tabular whitespace-nowrap">
                                                    {formatBytes(file.size_bytes)}
                                                </td>
                                                <td className="py-2.5 px-4 text-right whitespace-nowrap">
                                                    <div
                                                        className="inline-flex items-center gap-1.5"
                                                        onClick={(e) => e.stopPropagation()}
                                                    >
                                                        {hcxpcapngAvailable && !file.hash_file && (
                                                            <button
                                                                type="button"
                                                                disabled={isExtracting}
                                                                onClick={() => void handleLootExtract(file)}
                                                                title="Extract hashcat mode-22000 hash from capture"
                                                                className="px-2 py-1 rounded bg-surface-2 hover:bg-surface-3 border border-border text-[11px] text-muted-foreground hover:text-foreground inline-flex items-center gap-1 cursor-pointer disabled:opacity-50"
                                                            >
                                                                {isExtracting ? (
                                                                    <Loader2 className="w-3 h-3 animate-spin" />
                                                                ) : (
                                                                    <KeyRound className="w-3 h-3" />
                                                                )}
                                                                Extract
                                                            </button>
                                                        )}
                                                        {(file.hash_file || hcxpcapngAvailable) && (
                                                            <button
                                                                type="button"
                                                                disabled={
                                                                    !hashcatAvailable ||
                                                                    hashcatActive ||
                                                                    isExtracting
                                                                }
                                                                onClick={() => void handleLootCrack(file)}
                                                                title={
                                                                    hashcatAvailable
                                                                        ? "Run hashcat mode 22000 wordlist attack"
                                                                        : "Install hashcat to crack"
                                                                }
                                                                className="px-2 py-1 rounded bg-signal-warn/15 hover:bg-signal-warn hover:text-surface-0 border border-signal-warn/40 text-signal-warn text-[11px] inline-flex items-center gap-1 cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                                                            >
                                                                {isCrackingThis ? (
                                                                    <Loader2 className="w-3 h-3 animate-spin" />
                                                                ) : (
                                                                    <Rocket className="w-3 h-3" />
                                                                )}
                                                                Crack
                                                            </button>
                                                        )}
                                                        <button
                                                            type="button"
                                                            onClick={() => copyPath(file.hash_file || file.path)}
                                                            title={file.hash_file || file.path}
                                                            className="px-2 py-1 rounded bg-surface-2 hover:bg-surface-3 border border-border text-[11px] text-muted-foreground hover:text-foreground inline-flex items-center gap-1 cursor-pointer"
                                                        >
                                                            {copiedPath === (file.hash_file || file.path) ? (
                                                                <>
                                                                    <Check className="w-3 h-3 text-signal-good" />
                                                                    Copied
                                                                </>
                                                            ) : (
                                                                <>
                                                                    <Copy className="w-3 h-3" />
                                                                    Copy
                                                                </>
                                                            )}
                                                        </button>
                                                        <button
                                                            type="button"
                                                            onClick={() => {
                                                                void revealItemInDir(
                                                                    file.hash_file || file.path
                                                                ).catch(() => copyPath(file.path));
                                                            }}
                                                            title="Reveal in file manager"
                                                            className="p-1.5 rounded bg-surface-2 hover:bg-surface-3 border border-border text-muted-foreground hover:text-foreground inline-flex items-center cursor-pointer"
                                                        >
                                                            <FolderOpen className="w-3 h-3" />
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
            </div>
                </>
            )}

            {quickSelectOpen &&
                quickSelectRect &&
                typeof document !== "undefined" &&
                createPortal(
                    <div
                        ref={quickSelectMenuRef}
                        role="listbox"
                        aria-label="Quick Select discovered access points"
                        className="fixed z-[100] rounded-md bg-surface-1 border border-border-strong shadow-2xl overflow-y-auto divide-y divide-border/50"
                        style={{
                            left: quickSelectRect.left,
                            top: quickSelectRect.top,
                            width: quickSelectRect.width,
                            maxHeight: quickSelectRect.maxHeight,
                        }}
                    >
                        {discoveredList.map((ap) => {
                            const active =
                                targetBssid.trim().toUpperCase() ===
                                ap.bssid.toUpperCase();
                            return (
                                <button
                                    key={ap.bssid}
                                    type="button"
                                    role="option"
                                    aria-selected={active}
                                    onClick={() => {
                                        setTargetBssid(ap.bssid.toUpperCase());
                                        setTargetChannel(
                                            ap.channel > 0 ? ap.channel : null
                                        );
                                        setProtocolOverride("");
                                        setWpsOverride("auto");
                                        setQuickSelectOpen(false);
                                    }}
                                    className={cn(
                                        "w-full text-left px-2.5 py-2 font-mono text-[11px] flex items-center justify-between gap-2 transition-colors cursor-pointer",
                                        active
                                            ? "bg-signal-warn/15 text-signal-warn"
                                            : "text-muted-foreground hover:bg-surface-2 hover:text-foreground"
                                    )}
                                >
                                    <span className="truncate">
                                        {ap.ssid || "<hidden>"}{" "}
                                        <span className="text-dim">
                                            ({ap.bssid})
                                        </span>
                                    </span>
                                    <span className="shrink-0 text-[10px] num-tabular">
                                        CH{ap.channel} · {ap.rssi} dBm
                                    </span>
                                </button>
                            );
                        })}
                    </div>,
                    document.body
                )}
        </div>
    );
}
