import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Share2 } from "lucide-react";
import { isTauriRuntime, type BeaconFrame } from "../types/capture";
import { summarize } from "./channelStats";
import { cn } from "../components/ui/tooltip";

export function DeckShare({
    beacons,
    active,
}: {
    beacons: Map<string, BeaconFrame>;
    active: boolean;
}) {
    const [enabled, setEnabled] = useState(false);
    const [status, setStatus] = useState("");
    const latest = useRef(beacons);

    useEffect(() => {
        latest.current = beacons;
    }, [beacons]);

    useEffect(() => {
        if (!enabled || !active) return;
        let closed = false;
        let timer: number | undefined;

        async function tick() {
            const now = Date.now();
            const channels = summarize(latest.current.values(), now);
            if (!isTauriRuntime()) {
                if (!closed) setStatus("Tauri bridge required to publish.");
                return;
            }
            try {
                await invoke("publish_channel_summary", { now, channels });
                if (!closed) {
                    setStatus(
                        channels.length
                            ? `Published ${new Date(now).toLocaleTimeString()} · CH ${channels
                                  .map((row) => row.channel)
                                  .join(", ")}`
                            : "No recent 2.4 GHz samples"
                    );
                }
            } catch {
                if (!closed) setStatus("Share unavailable. Check local Aether build.");
            }
            if (!closed) timer = window.setTimeout(tick, 2000);
        }

        void tick();
        return () => {
            closed = true;
            window.clearTimeout(timer);
        };
    }, [active, enabled]);

    return (
        <div className="flex flex-wrap items-center gap-3">
            <button
                type="button"
                aria-pressed={enabled}
                title="Publish 2.4 GHz channel counts, strongest RSSI and observation time locally every two seconds. Only samples from the past 15 seconds count. No device names or addresses are shared."
                onClick={() => {
                    setStatus("");
                    setEnabled((prev) => !prev);
                }}
                className={cn(
                    "h-8 px-3 rounded-md font-mono text-[11px] border transition-colors inline-flex items-center gap-1.5 cursor-pointer",
                    enabled
                        ? "bg-primary/15 border-primary/50 text-primary hover:bg-primary/25"
                        : "bg-surface-2 border-border text-muted-foreground hover:text-foreground hover:border-border-strong"
                )}
            >
                <Share2 className="w-3.5 h-3.5" />
                {enabled ? "Stop Signal Deck" : "Share with Signal Deck"}
            </button>
            <span className="font-mono text-[11px] text-muted-foreground" role="status">
                {!enabled
                    ? "Local aggregate summaries off"
                    : !active
                        ? "Waiting for active capture"
                        : status || "Preparing summary…"}
            </span>
        </div>
    );
}
