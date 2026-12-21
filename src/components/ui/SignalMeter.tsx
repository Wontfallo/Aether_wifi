import { bandOf } from "../../pages/channelStats";
import { cn } from "./tooltip";

export interface SignalQuality {
    label: "Strong" | "Good" | "Fair" | "Weak";
    bars: number;
    textClass: string;
    barClass: string;
    percent: number;
}

export function getSignalQuality(rssi: number): SignalQuality {
    const percent = Math.max(4, Math.min(100, Math.round(((rssi + 98) / 68) * 100)));
    if (rssi >= -55) {
        return {
            label: "Strong",
            bars: 4,
            textClass: "text-signal-good",
            barClass: "bg-signal-good",
            percent,
        };
    }
    if (rssi >= -68) {
        return {
            label: "Good",
            bars: 3,
            textClass: "text-primary",
            barClass: "bg-primary",
            percent,
        };
    }
    if (rssi >= -80) {
        return {
            label: "Fair",
            bars: 2,
            textClass: "text-signal-warn",
            barClass: "bg-signal-warn",
            percent,
        };
    }
    return {
        label: "Weak",
        bars: 1,
        textClass: "text-danger",
        barClass: "bg-danger",
        percent,
    };
}

export function SignalBars({ rssi, className }: { rssi: number; className?: string }) {
    const q = getSignalQuality(rssi);
    const heights = ["h-1.5", "h-2.5", "h-3.5", "h-4"];

    return (
        <div className={cn("inline-flex items-end gap-0.5", className)} aria-hidden="true">
            {heights.map((h, i) => (
                <span
                    key={i}
                    className={cn(
                        "w-1 rounded-[1px] transition-colors",
                        h,
                        i < q.bars ? q.barClass : "bg-surface-3"
                    )}
                />
            ))}
        </div>
    );
}

export function BandPill({ frequencyMhz }: { frequencyMhz: number }) {
    const band = bandOf(frequencyMhz);
    if (band === "2.4") {
        return (
            <span className="inline-flex items-center px-1.5 py-0.5 rounded text-[10px] font-mono font-medium bg-band-24/12 text-band-24 border border-band-24/25">
                2.4G
            </span>
        );
    }
    if (band === "5") {
        return (
            <span className="inline-flex items-center px-1.5 py-0.5 rounded text-[10px] font-mono font-medium bg-band-5/12 text-band-5 border border-band-5/25">
                5G
            </span>
        );
    }
    if (band === "6") {
        return (
            <span className="inline-flex items-center px-1.5 py-0.5 rounded text-[10px] font-mono font-medium bg-band-6/12 text-band-6 border border-band-6/25">
                6G
            </span>
        );
    }
    return (
        <span className="inline-flex items-center px-1.5 py-0.5 rounded text-[10px] font-mono font-medium bg-surface-2 text-muted-foreground border border-border">
            RF
        </span>
    );
}

export function formatRelativeAge(timestampMs: number, now: number): string {
    const diffSec = Math.max(0, Math.floor((now - timestampMs) / 1000));
    if (diffSec < 3) return "now";
    if (diffSec < 60) return `${diffSec}s`;
    const mins = Math.floor(diffSec / 60);
    return `${mins}m`;
}
