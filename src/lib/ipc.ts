/**
 * Dual-transport IPC bridge for Aether UI.
 *
 * - Inside the Tauri desktop WebView: delegates directly to `@tauri-apps/api`.
 * - Inside any browser served by `aether-web` (or Vite dev with proxy):
 *   dispatches `invoke()` over `POST /api/invoke/:cmd` and multiplexes
 *   `listen()` events over a single auto-reconnecting WebSocket (`/api/ws`).
 */

import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen as tauriListen, type UnlistenFn } from "@tauri-apps/api/event";
import { revealItemInDir as tauriRevealItemInDir } from "@tauri-apps/plugin-opener";

export type { UnlistenFn };

export interface AetherEvent<T> {
    event: string;
    payload: T;
}

type EventHandler = (event: AetherEvent<unknown>) => void;

interface ApiResponse<T> {
    ok: boolean;
    data?: T;
    error?: string;
}

/** True when running inside the Tauri desktop WebView. */
export function isTauriDesktop(): boolean {
    return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** True when served by `aether-web` (or Vite dev with `VITE_AETHER_WEB=1`). */
export function isWebBackend(): boolean {
    if (typeof window === "undefined") return false;
    return (
        "__AETHER_WEB__" in window ||
        (import.meta.env as Record<string, string | undefined>).VITE_AETHER_WEB === "1"
    );
}

/** True when either the Tauri desktop backend or `aether-web` HTTP/WS backend is available. */
export function isBackendAvailable(): boolean {
    return isTauriDesktop() || isWebBackend();
}

// ─────────────────────────────────────────────────
// Shared auto-reconnecting WebSocket hub (Web mode)
// ─────────────────────────────────────────────────

const listeners = new Map<string, Set<EventHandler>>();
let ws: WebSocket | null = null;
let reconnectTimer: number | null = null;
let reconnectDelayMs = 250;

function totalListenerCount(): number {
    let total = 0;
    for (const set of listeners.values()) {
        total += set.size;
    }
    return total;
}

function scheduleReconnect() {
    if (reconnectTimer !== null || totalListenerCount() === 0) return;
    reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        ensureWebSocket();
    }, reconnectDelayMs);
    reconnectDelayMs = Math.min(reconnectDelayMs * 2, 2000);
}

function ensureWebSocket() {
    if (typeof window === "undefined") return;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
        return;
    }

    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${proto}//${window.location.host}/api/ws`;
    const socket = new WebSocket(url);
    ws = socket;

    socket.onopen = () => {
        reconnectDelayMs = 250;
    };

    socket.onmessage = (msg) => {
        if (typeof msg.data !== "string") return;
        let parsed: { event?: string; payload?: unknown };
        try {
            parsed = JSON.parse(msg.data) as { event?: string; payload?: unknown };
        } catch {
            return;
        }
        if (!parsed.event) return;
        const handlers = listeners.get(parsed.event);
        if (!handlers || handlers.size === 0) return;
        const evt: AetherEvent<unknown> = {
            event: parsed.event,
            payload: parsed.payload,
        };
        for (const fn of handlers) {
            try {
                fn(evt);
            } catch (err) {
                console.error(`[aether-ws] listener error for '${parsed.event}':`, err);
            }
        }
    };

    socket.onclose = () => {
        if (ws === socket) {
            ws = null;
        }
        scheduleReconnect();
    };

    socket.onerror = () => {
        // onclose fires right after onerror and schedules reconnect.
    };
}

// ─────────────────────────────────────────────────
// Public IPC API (drop-in replacement for Tauri APIs)
// ─────────────────────────────────────────────────

export async function invoke<T>(
    cmd: string,
    args?: Record<string, unknown>
): Promise<T> {
    if (isTauriDesktop()) {
        return tauriInvoke<T>(cmd, args);
    }

    const res = await fetch(`/api/invoke/${encodeURIComponent(cmd)}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(args ?? {}),
    });

    let body: ApiResponse<T> | null = null;
    try {
        body = (await res.json()) as ApiResponse<T>;
    } catch {
        // Fall through to status text error
    }

    if (!res.ok || !body || !body.ok) {
        const msg = body?.error || `Backend request '${cmd}' failed (HTTP ${res.status})`;
        throw new Error(msg);
    }

    return body.data as T;
}

export async function listen<T>(
    event: string,
    handler: (event: AetherEvent<T>) => void
): Promise<UnlistenFn> {
    if (isTauriDesktop()) {
        return tauriListen<T>(event, (e) =>
            handler({ event: e.event, payload: e.payload })
        );
    }

    let set = listeners.get(event);
    if (!set) {
        set = new Set();
        listeners.set(event, set);
    }
    const wrapped: EventHandler = (e) => handler(e as AetherEvent<T>);
    set.add(wrapped);
    ensureWebSocket();

    return () => {
        const current = listeners.get(event);
        if (current) {
            current.delete(wrapped);
            if (current.size === 0) {
                listeners.delete(event);
            }
        }
        if (totalListenerCount() === 0) {
            if (reconnectTimer !== null) {
                window.clearTimeout(reconnectTimer);
                reconnectTimer = null;
            }
            if (ws) {
                ws.close();
                ws = null;
            }
        }
    };
}

export async function revealItemInDir(path: string): Promise<void> {
    if (isTauriDesktop()) {
        return tauriRevealItemInDir(path);
    }
    throw new Error("Reveal in file manager is unavailable in browser mode.");
}
