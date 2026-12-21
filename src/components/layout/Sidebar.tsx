import { useState } from "react";
import {
    Activity,
    Crosshair,
    ShieldAlert,
    LayoutGrid,
    Stethoscope,
    SlidersHorizontal,
    PanelLeftClose,
    PanelLeftOpen,
} from "lucide-react";
import { Link, useLocation } from "react-router-dom";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger, cn } from "../ui/tooltip";
import { useBeaconCapture } from "../../hooks/useBeaconCapture";

interface NavItem {
    id: string;
    icon: typeof LayoutGrid;
    label: string;
    shortDesc: string;
    path: string;
    section: "monitor" | "operations" | "system";
    accent?: "primary" | "danger" | "warn" | "good";
}

const NAV_ITEMS: NavItem[] = [
    {
        id: "dashboard",
        icon: LayoutGrid,
        label: "Overview",
        shortDesc: "Access point table",
        path: "/",
        section: "monitor",
        accent: "primary",
    },
    {
        id: "spectrum",
        icon: Activity,
        label: "Spectrum",
        shortDesc: "2.4 / 5 / 6 GHz channels",
        path: "/spectrum",
        section: "monitor",
        accent: "primary",
    },
    {
        id: "hunt",
        icon: Crosshair,
        label: "Hunt Mode",
        shortDesc: "RSSI direction finder",
        path: "/hunt",
        section: "operations",
        accent: "danger",
    },
    {
        id: "audit",
        icon: ShieldAlert,
        label: "Audit Suite",
        shortDesc: "Wifite attacks & Pwnagotchi",
        path: "/audit",
        section: "operations",
        accent: "warn",
    },
    {
        id: "doctor",
        icon: Stethoscope,
        label: "Env Doctor",
        shortDesc: "WSL2 & driver checks",
        path: "/doctor",
        section: "system",
        accent: "good",
    },
    {
        id: "settings",
        icon: SlidersHorizontal,
        label: "Adapters",
        shortDesc: "Interface mode control",
        path: "/settings",
        section: "system",
        accent: "primary",
    },
];

const SECTIONS: { key: NavItem["section"]; label: string }[] = [
    { key: "monitor", label: "Monitor" },
    { key: "operations", label: "Operations" },
    { key: "system", label: "System" },
];

function AetherMark() {
    return (
        <svg
            viewBox="0 0 28 28"
            fill="none"
            className="w-7 h-7 shrink-0"
            aria-hidden="true"
        >
            <rect
                x="1"
                y="1"
                width="26"
                height="26"
                rx="6"
                fill="#111924"
                stroke="#253447"
                strokeWidth="1.25"
            />
            <path
                d="M7 18.5C9.2 13 11.6 9.5 14 9.5C16.4 9.5 18.8 13 21 18.5"
                stroke="#18E0C0"
                strokeWidth="1.75"
                strokeLinecap="round"
            />
            <path
                d="M10.2 18.5C11.4 15.6 12.7 13.7 14 13.7C15.3 13.7 16.6 15.6 17.8 18.5"
                stroke="#38BDF8"
                strokeWidth="1.5"
                strokeLinecap="round"
                opacity="0.85"
            />
            <circle cx="14" cy="18.5" r="1.6" fill="#18E0C0" />
        </svg>
    );
}

export function Sidebar() {
    const location = useLocation();
    const [collapsed, setCollapsed] = useState(false);
    const { beacons, isCapturing, envInfo } = useBeaconCapture();

    const activeAccentBar = (accent?: NavItem["accent"]) => {
        switch (accent) {
            case "danger":
                return "bg-danger";
            case "warn":
                return "bg-signal-warn";
            case "good":
                return "bg-signal-good";
            default:
                return "bg-primary";
        }
    };

    const activeIconText = (accent?: NavItem["accent"]) => {
        switch (accent) {
            case "danger":
                return "text-danger";
            case "warn":
                return "text-signal-warn";
            case "good":
                return "text-signal-good";
            default:
                return "text-primary";
        }
    };

    return (
        <aside
            className={cn(
                "h-screen bg-surface-1 border-r border-border flex flex-col shrink-0 z-40 transition-[width] duration-200 select-none",
                collapsed ? "w-16" : "w-56"
            )}
        >
            {/* Brand Header */}
            <div className="h-14 px-3.5 border-b border-border flex items-center justify-between gap-2">
                <Link
                    to="/"
                    className="flex items-center gap-2.5 min-w-0 focus-visible:outline-none"
                >
                    <AetherMark />
                    {!collapsed && (
                        <div className="min-w-0">
                            <div className="font-display font-bold text-sm tracking-[0.14em] text-foreground leading-none">
                                AETHER
                            </div>
                            <div className="font-mono text-[10px] text-dim mt-1 truncate">
                                RF CONSOLE · v0.1
                            </div>
                        </div>
                    )}
                </Link>
                {!collapsed && (
                    <button
                        type="button"
                        onClick={() => setCollapsed(true)}
                        title="Collapse sidebar"
                        aria-label="Collapse sidebar"
                        className="p-1.5 rounded-md text-dim hover:text-foreground hover:bg-surface-2 transition-colors cursor-pointer"
                    >
                        <PanelLeftClose className="w-4 h-4" />
                    </button>
                )}
            </div>

            {/* Navigation */}
            <TooltipProvider delayDuration={60}>
                <nav className="flex-1 overflow-y-auto py-4 px-2.5 space-y-5" aria-label="Main navigation">
                    {SECTIONS.map((section) => {
                        const items = NAV_ITEMS.filter((i) => i.section === section.key);
                        return (
                            <div key={section.key} className="space-y-1">
                                {!collapsed && (
                                    <div className="px-2.5 pb-1 text-[10px] font-mono uppercase tracking-[0.14em] text-dim">
                                        {section.label}
                                    </div>
                                )}
                                {items.map((item) => {
                                    const isActive = location.pathname === item.path;
                                    const Icon = item.icon;
                                    const badge =
                                        item.id === "dashboard" && beacons.size > 0
                                            ? beacons.size
                                            : null;

                                    const linkNode = (
                                        <Link
                                            to={item.path}
                                            aria-label={collapsed ? item.label : undefined}
                                            title={collapsed ? `${item.label} — ${item.shortDesc}` : undefined}
                                            aria-current={isActive ? "page" : undefined}
                                            className={cn(
                                                "relative flex items-center gap-3 rounded-md transition-colors cursor-pointer",
                                                collapsed
                                                    ? "h-10 w-10 mx-auto justify-center"
                                                    : "px-2.5 py-2",
                                                isActive
                                                    ? "bg-surface-2 text-foreground font-medium border border-border-strong"
                                                    : "text-muted-foreground hover:bg-surface-2/60 hover:text-foreground border border-transparent"
                                            )}
                                        >
                                            {isActive && (
                                                <span
                                                    className={cn(
                                                        "absolute left-0 top-2 bottom-2 w-0.5 rounded-r",
                                                        activeAccentBar(item.accent)
                                                    )}
                                                />
                                            )}
                                            <Icon
                                                className={cn(
                                                    "w-4 h-4 shrink-0",
                                                    isActive ? activeIconText(item.accent) : "text-muted-foreground"
                                                )}
                                                strokeWidth={isActive ? 2 : 1.75}
                                            />
                                            {!collapsed && (
                                                <>
                                                    <span className="text-[13px] truncate flex-1">
                                                        {item.label}
                                                    </span>
                                                    {badge !== null && (
                                                        <span className="font-mono text-[10px] num-tabular px-1.5 py-0.5 rounded bg-surface-0 border border-border text-primary">
                                                            {badge}
                                                        </span>
                                                    )}
                                                </>
                                            )}
                                        </Link>
                                    );

                                    if (collapsed) {
                                        return (
                                            <Tooltip key={item.id}>
                                                <TooltipTrigger asChild>{linkNode}</TooltipTrigger>
                                                <TooltipContent side="right">
                                                    <div className="font-medium text-foreground">{item.label}</div>
                                                    <div className="text-[10px] text-muted-foreground font-mono">
                                                        {item.shortDesc}
                                                    </div>
                                                </TooltipContent>
                                            </Tooltip>
                                        );
                                    }

                                    return <div key={item.id}>{linkNode}</div>;
                                })}
                            </div>
                        );
                    })}
                </nav>
            </TooltipProvider>

            {/* Footer Status & Expand Trigger */}
            <div className="p-2.5 border-t border-border">
                {collapsed ? (
                    <button
                        type="button"
                        onClick={() => setCollapsed(false)}
                        title="Expand sidebar"
                        aria-label="Expand sidebar"
                        className="w-10 h-10 mx-auto rounded-md flex items-center justify-center text-muted-foreground hover:text-foreground hover:bg-surface-2 transition-colors cursor-pointer"
                    >
                        <PanelLeftOpen className="w-4 h-4" />
                    </button>
                ) : (
                    <div className="px-2.5 py-2 rounded-md bg-surface-0 border border-border flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2 min-w-0">
                            <span
                                className={cn(
                                    "w-2 h-2 rounded-full shrink-0",
                                    isCapturing ? "bg-signal-good live-dot" : "bg-dim"
                                )}
                            />
                            <div className="min-w-0">
                                <div className="font-mono text-[11px] text-foreground truncate">
                                    {isCapturing ? "Sniffer Armed" : "Engine Ready"}
                                </div>
                                <div className="font-mono text-[10px] text-dim truncate">
                                    {envInfo
                                        ? `${envInfo.is_wsl ? "WSL2" : "Linux"} · ${envInfo.is_root ? "root" : "user"}`
                                        : "Local Bridge"}
                                </div>
                            </div>
                        </div>
                    </div>
                )}
            </div>
        </aside>
    );
}
