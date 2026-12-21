import { useState, useEffect, useCallback } from "react";
import { useNavigate } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import {
    Stethoscope,
    CheckCircle2,
    AlertTriangle,
    XCircle,
    Copy,
    Check,
    RefreshCw,
    ArrowRight,
} from "lucide-react";
import {
    formatTauriError,
    isTauriRuntime,
    type EnvironmentInfo,
    type NetworkInterface,
} from "../types/capture";
import { cn } from "../components/ui/tooltip";

type CheckStatus = "pass" | "warn" | "fail";

interface DiagnosticCheck {
    id: string;
    label: string;
    status: CheckStatus;
    detail: string;
    remediation?: string;
    actionLabel?: string;
    actionPath?: string;
}

export function EnvironmentDoctor() {
    const navigate = useNavigate();
    const [checks, setChecks] = useState<DiagnosticCheck[]>([]);
    const [envInfo, setEnvInfo] = useState<EnvironmentInfo | null>(null);
    const [isRunning, setIsRunning] = useState(false);
    const [copiedId, setCopiedId] = useState<string | null>(null);

    const runDiagnostics = useCallback(async () => {
        setIsRunning(true);
        const results: DiagnosticCheck[] = [];

        if (!isTauriRuntime()) {
            results.push({
                id: "runtime",
                label: "Tauri Native Runtime",
                status: "warn",
                detail: "Running in standalone browser preview. Hardware checks require launching Aether via ./aether.sh or cargo tauri dev.",
                remediation: "bash ./aether.sh",
            });
            setChecks(results);
            setIsRunning(false);
            return;
        }

        // Gather environment info + interfaces concurrently (both async in Rust)
        const [envRes, ifacesRes] = await Promise.allSettled([
            invoke<EnvironmentInfo>("get_environment_info"),
            invoke<NetworkInterface[]>("list_interfaces"),
        ]);

        const env = envRes.status === "fulfilled" ? envRes.value : null;
        setEnvInfo(env);

        if (env) {
            // Check 1: Root / capture privileges
            results.push({
                id: "privileges",
                label: "Capture Privileges (Root / CAP_NET_RAW)",
                status: env.is_root ? "pass" : "warn",
                detail: env.is_root
                    ? "Running with root privileges — libpcap capture, channel tuning, and packet injection are permitted."
                    : "Running as unprivileged user. Starting capture or switching monitor mode may fail without elevation.",
                remediation: env.is_root
                    ? undefined
                    : "Launch Aether with the one-command launcher:\n\nbash ./aether.sh",
            });

            // Check 2: Required Linux wireless tools
            const missingTools: string[] = [];
            if (!env.tools.iw) missingTools.push("iw");
            if (!env.tools.ip) missingTools.push("iproute2 (ip)");

            results.push({
                id: "tools",
                label: "Linux Wireless Stack Tools",
                status: missingTools.length === 0 ? "pass" : "fail",
                detail:
                    missingTools.length === 0
                        ? `iw, ip${env.tools.airmon_ng ? ", airmon-ng" : ""}${env.tools.nmcli ? ", nmcli" : ""} detected on PATH.`
                        : `Missing required tool(s): ${missingTools.join(", ")}.`,
                remediation:
                    missingTools.length > 0
                        ? "sudo apt update && sudo apt install -y iw iproute2 aircrack-ng"
                        : undefined,
            });

            // Check 2b: External audit & cracking engines (optional, auto-fallback)
            const hcxReady = !!env.tools.hcxdumptool && !!env.tools.hcxpcapngtool;
            results.push({
                id: "external-audit",
                label: "External Audit Engines (hcxdumptool / bettercap)",
                status: hcxReady ? "pass" : "warn",
                detail: hcxReady
                    ? `hcxdumptool ${env.tools.hcxdumptool_version ?? ""} + hcxpcapngtool ${env.tools.hcxpcapngtool_version ?? ""} detected — Auto mode will use the proven hcxdumptool engine.${env.tools.bettercap ? ` bettercap ${env.tools.bettercap_version ?? ""} also available (experimental).` : " bettercap not installed (optional)."}`
                    : `hcxdumptool ${env.tools.hcxdumptool ? env.tools.hcxdumptool_version ?? "(installed)" : "missing"} / hcxpcapngtool ${env.tools.hcxpcapngtool ? env.tools.hcxpcapngtool_version ?? "(installed)" : "missing"}. Auto mode falls back to the native Rust engine.`,
                remediation: hcxReady
                    ? undefined
                    : "sudo apt update && sudo apt install -y hcxtools\n# optional: bettercap",
            });

            // Check 2c: Wifite-style WEP / WPS / handshake validation tools
            const wepReady =
                !!env.tools.airodump_ng &&
                !!env.tools.aireplay_ng &&
                !!env.tools.aircrack_ng &&
                !!env.tools.packetforge_ng;
            const wpsReady = !!env.tools.reaver || !!env.tools.bully;
            const validatorReady = !!env.tools.tshark || !!env.tools.cowpatty;
            const missingWifite: string[] = [];
            if (!env.tools.airodump_ng) missingWifite.push("airodump-ng");
            if (!env.tools.aireplay_ng) missingWifite.push("aireplay-ng");
            if (!env.tools.aircrack_ng) missingWifite.push("aircrack-ng");
            if (!env.tools.packetforge_ng) missingWifite.push("packetforge-ng");
            if (!wpsReady) missingWifite.push("reaver / bully");
            if (!validatorReady) missingWifite.push("tshark / cowpatty");
            results.push({
                id: "wifite-tools",
                label: "Wifite Attack Tools (WEP / WPS / Handshake Validation)",
                status: wepReady && wpsReady && validatorReady ? "pass" : "warn",
                detail:
                    missingWifite.length === 0
                        ? `WEP: airodump-ng + aireplay-ng + aircrack-ng + packetforge-ng ready. WPS: ${env.tools.reaver ? "reaver" : ""}${env.tools.reaver && env.tools.bully ? " + " : ""}${env.tools.bully ? "bully" : ""} ready${env.tools.wash ? " (wash available)" : ""}. Handshake validation: ${env.tools.tshark ? "tshark" : ""}${env.tools.tshark && env.tools.cowpatty ? " + " : ""}${env.tools.cowpatty ? "cowpatty" : ""} ready.`
                        : `Missing optional Wifite-stack tool(s): ${missingWifite.join(", ")}.`,
                remediation:
                    missingWifite.length > 0
                        ? "sudo apt update && sudo apt install -y aircrack-ng reaver bully tshark cowpatty"
                        : undefined,
            });

            results.push({
                id: "hashcat",
                label: "Hashcat Post-Processing / GPU",
                status: env.tools.hashcat ? "pass" : "warn",
                detail: env.tools.hashcat
                    ? `hashcat ${env.tools.hashcat_version ?? ""} detected on PATH. Loot Chest can extract mode-22000 hashes and automate cracking.`
                    : "hashcat not installed. Loot Chest can still extract .22000 hash files, but automated cracking is disabled.",
                remediation: env.tools.hashcat
                    ? undefined
                    : "sudo apt update && sudo apt install -y hashcat",
            });
        }

        if (ifacesRes.status === "fulfilled") {
            const interfaces = ifacesRes.value;
            const wireless = interfaces.filter((i) => i.is_wireless);

            // Check 3: Wireless adapters
            results.push({
                id: "wireless",
                label: "Wireless Adapter Detection",
                status: wireless.length > 0 ? "pass" : "fail",
                detail:
                    wireless.length > 0
                        ? `Detected ${wireless.length} WiFi adapter(s): ${wireless
                              .map((w) => `${w.name} [${w.driver || "driver unknown"}]`)
                              .join(", ")}`
                        : `Detected ${interfaces.length} non-wireless interface(s), but zero 802.11 adapters.`,
                remediation:
                    wireless.length === 0
                        ? env?.is_wsl
                            ? "WSL2 requires usbipd passthrough from Windows PowerShell (Admin):\n\n.\\scripts\\attach_wsl_wifi.ps1 -WslHost \"kali-linux\" -AdapterName \"802.11\"\n\nOr manually:\nusbipd list\nusbipd bind --busid <BUSID>\nusbipd attach --wsl --busid <BUSID>"
                            : "Connect a Linux-compatible USB WiFi adapter and re-scan."
                        : undefined,
            });

            // Check 4: Monitor mode readiness
            const monitorIfaces = wireless.filter((w) => w.mode === "monitor");
            results.push({
                id: "monitor",
                label: "Monitor Mode Readiness",
                status: monitorIfaces.length > 0 ? "pass" : wireless.length > 0 ? "warn" : "fail",
                detail:
                    monitorIfaces.length > 0
                        ? `Ready on ${monitorIfaces.map((i) => i.name).join(", ")} (Monitor mode active).`
                        : wireless.length > 0
                            ? `${wireless.map((w) => w.name).join(", ")} currently in Managed mode. Monitor mode is required for raw 802.11 sniffing.`
                            : "No wireless adapter available to place in Monitor mode.",
                actionLabel: monitorIfaces.length === 0 && wireless.length > 0 ? "Open Adapters" : undefined,
                actionPath: "/settings",
                remediation:
                    monitorIfaces.length === 0 && wireless.length > 0
                        ? `sudo ip link set ${wireless[0].name} down\nsudo iw ${wireless[0].name} set type monitor\nsudo ip link set ${wireless[0].name} up`
                        : undefined,
            });

            // Check 5: WSL2 context
            if (env?.is_wsl) {
                results.push({
                    id: "wsl",
                    label: "WSL2 Kernel Environment",
                    status: wireless.length > 0 ? "pass" : "warn",
                    detail:
                        wireless.length > 0
                            ? `Running under WSL2 (${env.kernel_release}) with USB wireless adapter attached.`
                            : `Running under WSL2 (${env.kernel_release}). Attach a USB WiFi adapter via usbipd-win.`,
                });
            }

            // Check 6: Kernel driver notes
            for (const iface of wireless) {
                if (!iface.driver) continue;
                const d = iface.driver.toLowerCase();
                if (d.includes("rtl88") || d.includes("8812") || d.includes("8814") || d.includes("rtw88")) {
                    results.push({
                        id: `driver-${iface.name}`,
                        label: `Driver Profile: ${iface.name} (${iface.driver})`,
                        status: "pass",
                        detail: `Realtek wireless driver detected. Supports monitor mode & frame injection with DKMS / rtw88 drivers.`,
                    });
                } else if (d.includes("ath9k") || d.includes("ath10k") || d.includes("mt79") || d.includes("mt76")) {
                    results.push({
                        id: `driver-${iface.name}`,
                        label: `Driver Profile: ${iface.name} (${iface.driver})`,
                        status: "pass",
                        detail: `Native mainline monitor-mode chipset (${iface.driver}) — strong capture & injection support.`,
                    });
                } else {
                    results.push({
                        id: `driver-${iface.name}`,
                        label: `Driver Profile: ${iface.name} (${iface.driver})`,
                        status: "pass",
                        detail: `Kernel module '${iface.driver}' bound to ${iface.name}.`,
                    });
                }
            }
        } else {
            results.push({
                id: "interfaces",
                label: "Network Interface Discovery",
                status: "fail",
                detail: `Failed to enumerate interfaces: ${formatTauriError(ifacesRes.reason)}`,
                remediation: "Ensure iw and iproute2 are installed and run Aether with sudo.",
            });
        }

        setChecks(results);
        setIsRunning(false);
    }, []);

    useEffect(() => {
        void runDiagnostics();
    }, [runDiagnostics]);

    const copyToClipboard = (text: string, id: string) => {
        navigator.clipboard.writeText(text).then(() => {
            setCopiedId(id);
            window.setTimeout(() => setCopiedId((c) => (c === id ? null : c)), 1800);
        });
    };

    const passCount = checks.filter((c) => c.status === "pass").length;
    const warnCount = checks.filter((c) => c.status === "warn").length;
    const failCount = checks.filter((c) => c.status === "fail").length;

    return (
        <div className="h-full min-h-0 flex flex-col gap-4">
            {/* Header */}
            <div className="flex flex-wrap items-center justify-between gap-3 shrink-0">
                <div>
                    <h1 className="font-display text-xl font-bold tracking-tight text-foreground flex items-center gap-2.5">
                        <Stethoscope className="w-5 h-5 text-signal-good" />
                        Environment Doctor
                    </h1>
                    <p className="text-xs text-muted-foreground mt-0.5">
                        System privilege, kernel driver, WSL2 passthrough, and monitor-mode diagnostics
                        {envInfo ? ` · Kernel ${envInfo.kernel_release}` : ""}
                    </p>
                </div>

                <button
                    type="button"
                    onClick={() => void runDiagnostics()}
                    disabled={isRunning}
                    className="h-9 px-3.5 rounded-md bg-surface-2 hover:bg-surface-3 border border-border-strong text-foreground text-xs font-medium inline-flex items-center gap-2 transition-colors cursor-pointer disabled:opacity-50"
                >
                    <RefreshCw className={cn("w-3.5 h-3.5", isRunning && "animate-spin")} />
                    Re-scan System
                </button>
            </div>

            {/* Summary Strip */}
            <div className="grid grid-cols-3 gap-3 shrink-0">
                <div className="panel p-4 flex items-center justify-between">
                    <div>
                        <div className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                            Passed
                        </div>
                        <div className="font-mono text-2xl font-bold text-signal-good num-tabular mt-0.5">
                            {passCount}
                        </div>
                    </div>
                    <CheckCircle2 className="w-5 h-5 text-signal-good/70" />
                </div>
                <div className="panel p-4 flex items-center justify-between">
                    <div>
                        <div className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                            Warnings
                        </div>
                        <div className="font-mono text-2xl font-bold text-signal-warn num-tabular mt-0.5">
                            {warnCount}
                        </div>
                    </div>
                    <AlertTriangle className="w-5 h-5 text-signal-warn/70" />
                </div>
                <div className="panel p-4 flex items-center justify-between">
                    <div>
                        <div className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                            Failures
                        </div>
                        <div className="font-mono text-2xl font-bold text-danger num-tabular mt-0.5">
                            {failCount}
                        </div>
                    </div>
                    <XCircle className="w-5 h-5 text-danger/70" />
                </div>
            </div>

            {/* Diagnostics List */}
            <div className="flex-1 min-h-0 overflow-y-auto space-y-3 pr-1">
                {isRunning && checks.length === 0 ? (
                    <div className="panel p-12 flex flex-col items-center justify-center">
                        <RefreshCw className="w-6 h-6 text-primary animate-spin mb-3" />
                        <p className="font-mono text-xs text-muted-foreground">
                            Inspecting environment and wireless stack…
                        </p>
                    </div>
                ) : (
                    checks.map((check) => (
                        <div
                            key={check.id}
                            className={cn(
                                "panel p-4 border-l-2",
                                check.status === "fail"
                                    ? "border-l-danger"
                                    : check.status === "warn"
                                        ? "border-l-signal-warn"
                                        : "border-l-signal-good"
                            )}
                        >
                            <div className="flex flex-wrap items-start justify-between gap-3">
                                <div className="flex items-start gap-2.5 min-w-0">
                                    {check.status === "pass" && (
                                        <CheckCircle2 className="w-4 h-4 text-signal-good shrink-0 mt-0.5" />
                                    )}
                                    {check.status === "warn" && (
                                        <AlertTriangle className="w-4 h-4 text-signal-warn shrink-0 mt-0.5" />
                                    )}
                                    {check.status === "fail" && (
                                        <XCircle className="w-4 h-4 text-danger shrink-0 mt-0.5" />
                                    )}
                                    <div>
                                        <h3 className="text-sm font-semibold text-foreground">
                                            {check.label}
                                        </h3>
                                        <p className="text-xs text-muted-foreground mt-1 leading-relaxed">
                                            {check.detail}
                                        </p>
                                    </div>
                                </div>

                                {check.actionLabel && check.actionPath && (
                                    <button
                                        type="button"
                                        onClick={() => navigate(check.actionPath!)}
                                        className="h-8 px-3 rounded-md bg-surface-2 hover:bg-surface-3 border border-border-strong text-xs font-medium text-foreground inline-flex items-center gap-1.5 cursor-pointer shrink-0"
                                    >
                                        {check.actionLabel}
                                        <ArrowRight className="w-3.5 h-3.5" />
                                    </button>
                                )}
                            </div>

                            {check.remediation && (
                                <div className="mt-3 ml-6 bg-surface-0 border border-border rounded-md p-3 relative">
                                    <button
                                        type="button"
                                        onClick={() => copyToClipboard(check.remediation!, check.id)}
                                        className="absolute top-2 right-2 h-7 px-2 rounded bg-surface-2 hover:bg-surface-3 border border-border text-[11px] font-mono text-muted-foreground hover:text-foreground inline-flex items-center gap-1 cursor-pointer"
                                    >
                                        {copiedId === check.id ? (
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
                                    <pre className="font-mono text-[11px] text-primary/90 whitespace-pre-wrap leading-relaxed pr-20">
                                        {check.remediation}
                                    </pre>
                                </div>
                            )}
                        </div>
                    ))
                )}
            </div>
        </div>
    );
}
