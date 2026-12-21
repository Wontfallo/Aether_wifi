import {
    CheckCircle2,
    CircleSlash,
    Coffee,
    Flame,
    Hash,
    KeyRound,
    Layers,
    Loader2,
    Radio,
    RefreshCw,
    Scissors,
    Shuffle,
    Sparkles,
    Wifi,
    type LucideIcon,
} from "lucide-react";
import type {
    AttackCatalog,
    AttackDefinition,
    AttackMode,
    AttackPlan,
} from "../../types/capture";
import { cn } from "../ui/tooltip";

export type AttackPreset =
    | "auto"
    | "include_all"
    | "exclude_wps"
    | "exclude_wep"
    | "only_wep"
    | "only_wpa"
    | "only_wps";

interface AttackMatrixProps {
    catalog: AttackCatalog | null;
    modes: Record<string, AttackMode>;
    onModeChange: (id: string, mode: AttackMode) => void;
    autoSelect: boolean;
    onAutoSelectChange: (value: boolean) => void;
    plan: AttackPlan | null;
    planLoading: boolean;
    disabled: boolean;
    onPreset: (preset: AttackPreset) => void;
}

const ATTACK_ICONS: Record<string, LucideIcon> = {
    arp_replay: RefreshCw,
    fragmentation: Layers,
    chopchop: Scissors,
    caffe_latte: Coffee,
    p0841: Shuffle,
    hirte: Flame,
    pmkid: KeyRound,
    handshake: Radio,
    wps_pixie: Sparkles,
    wps_pin: Hash,
};

const GROUP_META: Record<
    string,
    { title: string; subtitle: string; text: string; bg: string; border: string }
> = {
    wps: {
        title: "WPS",
        subtitle: "Wi-Fi Protected Setup — Pixie Dust → PIN fallback",
        text: "text-primary",
        bg: "bg-primary/10",
        border: "border-primary/30",
    },
    wpa: {
        title: "WPA / WPA2",
        subtitle: "PMKID + 4-way handshake → hashcat mode 22000",
        text: "text-signal-warn",
        bg: "bg-signal-warn/10",
        border: "border-signal-warn/30",
    },
    wep: {
        title: "WEP",
        subtitle: "IV collection → aircrack-ng offline key recovery",
        text: "text-danger",
        bg: "bg-danger/10",
        border: "border-danger/30",
    },
};

const MODE_LABEL: Record<AttackMode, string> = {
    auto: "AUTO",
    include: "INCLUDE",
    exclude: "EXCLUDE",
};

const MODE_TITLE: Record<AttackMode, string> = {
    auto: "Auto — runs when the target protocol matches (click to force INCLUDE)",
    include: "Included — always try during automated audit (click to EXCLUDE)",
    exclude: "Excluded — never run during automated audit (click for AUTO)",
};

function nextMode(mode: AttackMode): AttackMode {
    if (mode === "auto") return "include";
    if (mode === "include") return "exclude";
    return "auto";
}

function AttackRow({
    attack,
    mode,
    planned,
    skippedReason,
    onCycle,
    disabled,
}: {
    attack: AttackDefinition;
    mode: AttackMode;
    planned: boolean;
    skippedReason?: string;
    onCycle: () => void;
    disabled: boolean;
}) {
    const Icon = ATTACK_ICONS[attack.id] ?? Wifi;
    const group = GROUP_META[attack.group] ?? GROUP_META.wpa;
    const excluded = mode === "exclude";

    return (
        <div
            className={cn(
                "rounded-md border px-2 py-1.5 flex items-start gap-2 transition-colors",
                excluded
                    ? "border-border/60 bg-surface-0/40 opacity-60"
                    : planned
                      ? "border-signal-warn/40 bg-surface-1"
                      : "border-border bg-surface-0/70"
            )}
        >
            <div
                className={cn(
                    "mt-0.5 w-6 h-6 rounded flex items-center justify-center shrink-0 border",
                    group.bg,
                    group.border,
                    group.text
                )}
            >
                <Icon className="w-3.5 h-3.5" />
            </div>
            <div className="min-w-0 flex-1">
                <div className="flex items-center gap-1.5 min-w-0">
                    <span
                        className={cn(
                            "font-mono text-[11px] font-semibold truncate",
                            excluded
                                ? "text-muted-foreground line-through"
                                : planned
                                  ? "text-foreground"
                                  : "text-muted-foreground"
                        )}
                    >
                        {attack.name}
                    </span>
                    {planned && (
                        <CheckCircle2 className="w-3 h-3 text-signal-warn shrink-0" />
                    )}
                    {attack.requires_client && (
                        <span
                            className="shrink-0 px-1 py-px rounded bg-surface-2 border border-border text-[9px] font-mono text-dim"
                            title="Needs an associated client (or successful fake-auth)"
                        >
                            client
                        </span>
                    )}
                </div>
                <p
                    className="font-mono text-[10px] leading-snug text-dim mt-0.5 line-clamp-2"
                    title={attack.description}
                >
                    {attack.description}
                </p>
                <p
                    className="font-mono text-[9px] text-muted-foreground/70 truncate mt-0.5"
                    title={attack.tool}
                >
                    {attack.tool}
                </p>
                {skippedReason && (
                    <p className="font-mono text-[9px] text-signal-warn/80 mt-0.5">
                        Skipped: {skippedReason}
                    </p>
                )}
            </div>
            <button
                type="button"
                disabled={disabled}
                onClick={onCycle}
                title={MODE_TITLE[mode]}
                aria-label={`${attack.name} selection mode: ${MODE_LABEL[mode]}. ${MODE_TITLE[mode]}`}
                className={cn(
                    "shrink-0 mt-0.5 h-6 px-1.5 rounded border font-mono text-[9px] tracking-wider inline-flex items-center gap-1 transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed",
                    mode === "include"
                        ? "bg-signal-warn/15 border-signal-warn/50 text-signal-warn"
                        : mode === "exclude"
                          ? "bg-danger/10 border-danger/40 text-danger"
                          : "bg-surface-0 border-border text-muted-foreground hover:border-border-strong hover:text-foreground"
                )}
            >
                {mode === "exclude" ? (
                    <CircleSlash className="w-2.5 h-2.5" />
                ) : mode === "include" ? (
                    <CheckCircle2 className="w-2.5 h-2.5" />
                ) : (
                    <span className="w-1.5 h-1.5 rounded-full bg-current opacity-70" />
                )}
                {MODE_LABEL[mode]}
            </button>
        </div>
    );
}

export function AttackMatrix({
    catalog,
    modes,
    onModeChange,
    autoSelect,
    onAutoSelectChange,
    plan,
    planLoading,
    disabled,
    onPreset,
}: AttackMatrixProps) {
    const plannedIds = new Set((plan?.attacks ?? []).map((a) => a.id));
    const skippedById = new Map(
        (plan?.skipped ?? []).map((s) => [s.id, s.reason])
    );

    const groups = ["wps", "wpa", "wep"] as const;

    const presets: { id: AttackPreset; label: string; hint: string }[] = [
        { id: "auto", label: "Auto", hint: "Reset all attacks to protocol-based auto selection" },
        { id: "include_all", label: "Try all", hint: "Include every attack" },
        { id: "exclude_wps", label: "No WPS", hint: "Exclude WPS attacks" },
        { id: "exclude_wep", label: "No WEP", hint: "Exclude WEP attacks" },
        { id: "only_wep", label: "WEP only", hint: "Only WEP attacks" },
        { id: "only_wpa", label: "WPA only", hint: "Only PMKID + 4-way handshake" },
        { id: "only_wps", label: "WPS only", hint: "Only Pixie Dust + PIN brute-force" },
    ];

    return (
        <div className="space-y-3">
            <div className="flex items-start justify-between gap-2 border-b border-border pb-2.5">
                <div>
                    <h2 className="font-mono text-xs uppercase tracking-wider text-signal-warn font-semibold">
                        Attack Selection
                    </h2>
                    <p className="font-mono text-[10px] text-dim mt-0.5 leading-snug">
                        Wifite playbook — pick what to try, what to exclude; auto-selects by target protocol.
                    </p>
                </div>
                <label
                    htmlFor="audit-auto-select"
                    className="shrink-0 inline-flex items-center gap-1.5 rounded border border-border bg-surface-0 px-2 py-1 font-mono text-[10px] text-muted-foreground cursor-pointer"
                    title="When on, the protocol default plan runs plus INCLUDE and minus EXCLUDE. When off, only INCLUDE attacks run."
                >
                    <input
                        id="audit-auto-select"
                        type="checkbox"
                        checked={autoSelect}
                        disabled={disabled}
                        onChange={(e) => onAutoSelectChange(e.target.checked)}
                        className="accent-signal-warn cursor-pointer"
                    />
                    Auto by protocol
                </label>
            </div>

            {/* Presets */}
            <div className="flex flex-wrap gap-1">
                {presets.map((preset) => (
                    <button
                        key={preset.id}
                        type="button"
                        disabled={disabled}
                        onClick={() => onPreset(preset.id)}
                        title={preset.hint}
                        className="h-6 px-2 rounded border border-border bg-surface-0 hover:bg-surface-2 hover:border-border-strong font-mono text-[10px] text-muted-foreground hover:text-foreground transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                    >
                        {preset.label}
                    </button>
                ))}
            </div>

            {/* Groups */}
            {!catalog ? (
                <div className="flex items-center gap-2 font-mono text-[11px] text-muted-foreground py-4">
                    <Loader2 className="w-3.5 h-3.5 animate-spin" />
                    Loading attack catalog…
                </div>
            ) : (
                <div className="space-y-3">
                    {groups.map((groupKey) => {
                        const attacks = catalog.attacks
                            .filter((a) => a.group === groupKey)
                            .sort((a, b) => a.order - b.order);
                        if (attacks.length === 0) return null;
                        const meta = GROUP_META[groupKey];
                        return (
                            <div key={groupKey} className="space-y-1.5">
                                <div className="flex items-center justify-between gap-2">
                                    <div className="flex items-center gap-1.5">
                                        <span
                                            className={cn(
                                                "font-mono text-[10px] uppercase tracking-wider font-semibold",
                                                meta.text
                                            )}
                                        >
                                            {meta.title}
                                        </span>
                                        <span className="font-mono text-[9px] text-dim truncate">
                                            {meta.subtitle}
                                        </span>
                                    </div>
                                    <span className="shrink-0 font-mono text-[9px] text-dim num-tabular">
                                        {
                                            attacks.filter((a) =>
                                                plannedIds.has(a.id)
                                            ).length
                                        }
                                        /{attacks.length}
                                    </span>
                                </div>
                                <div className="space-y-1.5">
                                    {attacks.map((attack) => {
                                        const mode = modes[attack.id] ?? "auto";
                                        return (
                                            <AttackRow
                                                key={attack.id}
                                                attack={attack}
                                                mode={mode}
                                                planned={plannedIds.has(attack.id)}
                                                skippedReason={skippedById.get(
                                                    attack.id
                                                )}
                                                onCycle={() =>
                                                    onModeChange(
                                                        attack.id,
                                                        nextMode(mode)
                                                    )
                                                }
                                                disabled={disabled}
                                            />
                                        );
                                    })}
                                </div>
                            </div>
                        );
                    })}
                </div>
            )}

            {/* Plan preview */}
            <div className="rounded-md border border-border bg-surface-0 p-2.5 space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-[10px] uppercase tracking-wider text-muted-foreground">
                        Execution Plan
                    </span>
                    <div className="flex items-center gap-1.5">
                        {planLoading && (
                            <Loader2 className="w-3 h-3 text-signal-warn animate-spin" />
                        )}
                        {plan && (
                            <span className="font-mono text-[9px] px-1.5 py-0.5 rounded bg-surface-2 border border-border text-muted-foreground">
                                {plan.protocol_label}
                                {plan.wps_advertised ? " + WPS" : ""}
                            </span>
                        )}
                    </div>
                </div>
                {plan && plan.attacks.length > 0 ? (
                    <div className="flex flex-wrap items-center gap-1">
                        {plan.attacks.map((attack, idx) => (
                            <span
                                key={attack.id}
                                className="font-mono text-[10px] inline-flex items-center gap-1"
                            >
                                {idx > 0 && (
                                    <span className="text-dim">→</span>
                                )}
                                <span className="px-1.5 py-0.5 rounded bg-signal-warn/10 border border-signal-warn/30 text-signal-warn">
                                    {idx + 1}. {attack.name}
                                </span>
                            </span>
                        ))}
                    </div>
                ) : (
                    <p className="font-mono text-[10px] text-dim">
                        {plan
                            ? "No attacks selected — pick at least one attack or choose a matching protocol."
                            : "Previewing attack plan…"}
                    </p>
                )}
                {plan?.note && (
                    <p className="font-mono text-[10px] text-signal-warn/85 leading-relaxed">
                        {plan.note}
                    </p>
                )}
                {plan && plan.skipped.length > 0 && (
                    <div className="space-y-0.5 pt-1 border-t border-border/50">
                        {plan.skipped.map((s, idx) => (
                            <p
                                key={`${s.id}-${idx}`}
                                className="font-mono text-[9px] text-dim truncate"
                                title={`${s.name}: ${s.reason}`}
                            >
                                <CircleSlash className="w-2.5 h-2.5 inline mr-1 -mt-0.5" />
                                {s.name} — {s.reason}
                            </p>
                        ))}
                    </div>
                )}
            </div>
        </div>
    );
}
