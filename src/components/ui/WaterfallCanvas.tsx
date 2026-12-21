/**
 * Real-time Scrolling RF Waterfall Spectrogram (Canvas 2D).
 *
 * Pixel-aligned to the Spectrum ECharts X-axis margins (`left: 58`, `right: 20`)
 * so every AP peak above drops straight into its live thermal waterfall band.
 * Blits existing spectrogram rows downward and paints only 1 new top row per sweep
 * (<0.5ms CPU even under software-rendered WebKitGTK).
 */

import { useEffect, useRef, useState } from "react";
import {
    BAND_AXES,
    SPECTRUM_CEIL_DBM,
    SPECTRUM_FLOOR_DBM,
    channelToFreqApprox,
    type RfBand,
} from "../../utils/rfSpectrum";

const PLOT_LEFT = 58;
const PLOT_RIGHT = 20;
const ROW_STEP_PX = 3;

// Precompute 256-entry RGB thermal-phosphor LUT (-100 dBm -> -20 dBm)
const COLOR_LUT = (() => {
    const stops: { pos: number; rgb: [number, number, number] }[] = [
        { pos: 0.0, rgb: [9, 12, 18] },       // -100 dBm: Obsidian noise floor
        { pos: 0.14, rgb: [12, 26, 46] },     // -89 dBm: Deep navy faint floor
        { pos: 0.30, rgb: [13, 86, 114] },    // -76 dBm: Oceanic cyan
        { pos: 0.48, rgb: [24, 224, 192] },   // -62 dBm: Aether phosphor teal
        { pos: 0.66, rgb: [52, 211, 153] },   // -47 dBm: Bright signal emerald
        { pos: 0.78, rgb: [245, 158, 11] },   // -38 dBm: High-energy amber
        { pos: 0.90, rgb: [244, 63, 94] },    // -28 dBm: Thermal coral peak
        { pos: 1.0, rgb: [255, 241, 242] },   // -20 dBm: White-hot burst
    ];

    const lut = new Uint8ClampedArray(256 * 3);
    for (let i = 0; i < 256; i++) {
        const t = i / 255;
        let lo = stops[0];
        let hi = stops[stops.length - 1];
        for (let s = 0; s < stops.length - 1; s++) {
            if (t >= stops[s].pos && t <= stops[s + 1].pos) {
                lo = stops[s];
                hi = stops[s + 1];
                break;
            }
        }
        const localT = hi.pos === lo.pos ? 0 : (t - lo.pos) / (hi.pos - lo.pos);
        lut[i * 3] = Math.round(lo.rgb[0] + (hi.rgb[0] - lo.rgb[0]) * localT);
        lut[i * 3 + 1] = Math.round(lo.rgb[1] + (hi.rgb[1] - lo.rgb[1]) * localT);
        lut[i * 3 + 2] = Math.round(lo.rgb[2] + (hi.rgb[2] - lo.rgb[2]) * localT);
    }
    return lut;
})();

export interface WaterfallCanvasProps {
    band: RfBand;
    /** Latest synthesized RF dBm row (length = BAND_AXES[band].gridSamples) */
    sweepValues: Float32Array;
    /** Increments on each new sweep to push a scrolling row */
    sweepId: number;
    /** Whether live capture is running */
    isLive: boolean;
    /** Selected AP geometry for synchronized vertical crosshair highlight */
    highlightChannel?: { centerCh: number; halfWidthCh: number; color: string } | null;
    /** Click handler returning clicked approximate channel number */
    onChannelClick?: (channel: number) => void;
    /** Reset counter to clear waterfall history */
    resetToken?: number;
}

export function WaterfallCanvas({
    band,
    sweepValues,
    sweepId,
    isLive,
    highlightChannel,
    onChannelClick,
    resetToken = 0,
}: WaterfallCanvasProps) {
    const containerRef = useRef<HTMLDivElement | null>(null);
    const dataCanvasRef = useRef<HTMLCanvasElement | null>(null);
    const lastSweepIdRef = useRef<number>(-1);
    const lastValuesRef = useRef<Float32Array>(sweepValues);
    lastValuesRef.current = sweepValues;

    const [size, setSize] = useState({ width: 640, height: 150 });
    const [hoverInfo, setHoverInfo] = useState<{
        x: number;
        ch: number;
        freq: number;
        dbm: number;
    } | null>(null);

    const axis = BAND_AXES[band];
    const span = axis.maxCh - axis.minCh;

    // Observe container resize smoothly
    useEffect(() => {
        const el = containerRef.current;
        if (!el) return;
        const update = () => {
            const rect = el.getBoundingClientRect();
            const w = Math.max(200, Math.floor(rect.width));
            const h = Math.max(90, Math.floor(rect.height));
            setSize((prev) => (prev.width === w && prev.height === h ? prev : { width: w, height: h }));
        };
        update();
        const ro = new ResizeObserver(update);
        ro.observe(el);
        return () => ro.disconnect();
    }, []);

    // Clear canvas cleanly when band changes, canvas resizes, or user resets
    useEffect(() => {
        const canvas = dataCanvasRef.current;
        if (!canvas) return;
        const plotW = Math.max(40, size.width - PLOT_LEFT - PLOT_RIGHT);
        const plotH = Math.max(40, size.height);
        if (canvas.width !== plotW || canvas.height !== plotH) {
            canvas.width = plotW;
            canvas.height = plotH;
        }
        const ctx = canvas.getContext("2d");
        if (!ctx) return;
        ctx.fillStyle = "#090C12";
        ctx.fillRect(0, 0, plotW, plotH);
        lastSweepIdRef.current = -1;
    }, [band, resetToken, size.width, size.height]);

    // Push a new top spectrogram row on every incoming sweep
    useEffect(() => {
        if (sweepId === lastSweepIdRef.current) return;
        if (!isLive && sweepId === 0) return;
        lastSweepIdRef.current = sweepId;

        const canvas = dataCanvasRef.current;
        if (!canvas || canvas.width < 10 || canvas.height < 10) return;
        const ctx = canvas.getContext("2d");
        if (!ctx) return;

        const w = canvas.width;
        const h = canvas.height;
        const values = sweepValues;
        if (values.length === 0) return;

        // Scroll existing spectrogram image downward by ROW_STEP_PX
        if (h > ROW_STEP_PX) {
            ctx.drawImage(canvas, 0, 0, w, h - ROW_STEP_PX, 0, ROW_STEP_PX, w, h - ROW_STEP_PX);
        }

        // Paint new horizontal RF energy row at y = 0..ROW_STEP_PX
        const img = ctx.createImageData(w, ROW_STEP_PX);
        const data = img.data;
        const dbmSpan = SPECTRUM_CEIL_DBM - SPECTRUM_FLOOR_DBM;
        const vLen = values.length;

        for (let x = 0; x < w; x++) {
            const fIdx = (x / Math.max(1, w - 1)) * (vLen - 1);
            const i0 = Math.floor(fIdx);
            const i1 = Math.min(vLen - 1, i0 + 1);
            const frac = fIdx - i0;
            const dbm = values[i0] + (values[i1] - values[i0]) * frac;

            const norm = Math.max(0, Math.min(1, (dbm - SPECTRUM_FLOOR_DBM) / dbmSpan));
            const lutIdx = Math.round(norm * 255) * 3;
            const r = COLOR_LUT[lutIdx];
            const g = COLOR_LUT[lutIdx + 1];
            const b = COLOR_LUT[lutIdx + 2];

            for (let row = 0; row < ROW_STEP_PX; row++) {
                const offset = (row * w + x) * 4;
                data[offset] = r;
                data[offset + 1] = g;
                data[offset + 2] = b;
                data[offset + 3] = 255;
            }
        }

        ctx.putImageData(img, 0, 0);
    }, [sweepId, sweepValues, isLive]);

    const plotW = Math.max(40, size.width - PLOT_LEFT - PLOT_RIGHT);
    const chToPercent = (ch: number) =>
        Math.max(0, Math.min(100, ((ch - axis.minCh) / span) * 100));

    // Compute time gutter markers based on 4 Hz (250ms/row -> 12 px/sec)
    const secondsVisible = Math.max(5, Math.round((size.height / ROW_STEP_PX) * 0.25));

    const handlePointerMove = (e: React.MouseEvent<HTMLDivElement>) => {
        const rect = e.currentTarget.getBoundingClientRect();
        const relX = e.clientX - rect.left - PLOT_LEFT;
        if (relX < 0 || relX > plotW) {
            setHoverInfo(null);
            return;
        }
        const ratio = relX / plotW;
        const ch = axis.minCh + ratio * span;
        const freq = channelToFreqApprox(ch, band);
        const vals = lastValuesRef.current;
        const idx = Math.min(vals.length - 1, Math.max(0, Math.round(ratio * (vals.length - 1))));
        const dbm = vals.length > 0 ? Math.round(vals[idx]) : SPECTRUM_FLOOR_DBM;
        setHoverInfo({ x: relX, ch, freq, dbm });
    };

    const handleClick = (e: React.MouseEvent<HTMLDivElement>) => {
        if (!onChannelClick) return;
        const rect = e.currentTarget.getBoundingClientRect();
        const relX = e.clientX - rect.left - PLOT_LEFT;
        if (relX < 0 || relX > plotW) return;
        const ch = Math.round(axis.minCh + (relX / plotW) * span);
        if (ch >= 1) onChannelClick(ch);
    };

    return (
        <div
            ref={containerRef}
            onMouseMove={handlePointerMove}
            onMouseLeave={() => setHoverInfo(null)}
            onClick={handleClick}
            className="relative w-full h-full select-none overflow-hidden bg-[#090C12] cursor-crosshair"
        >
            {/* Left Time Axis Gutter (matches ECharts grid.left = 58px) */}
            <div
                className="absolute top-0 bottom-0 left-0 flex flex-col justify-between py-2 pr-2.5 text-right font-mono text-[10px] text-dim pointer-events-none border-r border-border/60 bg-surface-0/80 z-10"
                style={{ width: PLOT_LEFT }}
            >
                <span className="text-muted-foreground">now</span>
                <span>-{Math.round(secondsVisible / 2)}s</span>
                <span>-{secondsVisible}s</span>
            </div>

            {/* Scrolling Spectrogram Plot Area */}
            <div
                className="absolute top-0 bottom-0 overflow-hidden"
                style={{ left: PLOT_LEFT, right: PLOT_RIGHT }}
            >
                <canvas
                    ref={dataCanvasRef}
                    className="block w-full h-full"
                    style={{ imageRendering: "pixelated" }}
                />

                {/* Subtle Vertical Primary Channel Guide Lines */}
                {band === "2.4" &&
                    [1, 6, 11].map((ch) => (
                        <div
                            key={ch}
                            className="absolute top-0 bottom-0 border-l border-dashed border-white/10 pointer-events-none"
                            style={{ left: `${chToPercent(ch)}%` }}
                        />
                    ))}

                {/* Highlighted / Selected AP Band Bracket + Center Crosshair */}
                {highlightChannel && (
                    <>
                        <div
                            className="absolute top-0 bottom-0 pointer-events-none"
                            style={{
                                left: `${chToPercent(highlightChannel.centerCh - highlightChannel.halfWidthCh)}%`,
                                width: `${Math.max(
                                    1,
                                    chToPercent(highlightChannel.centerCh + highlightChannel.halfWidthCh) -
                                        chToPercent(highlightChannel.centerCh - highlightChannel.halfWidthCh)
                                )}%`,
                                backgroundColor: `${highlightChannel.color}18`,
                                borderLeft: `1px solid ${highlightChannel.color}55`,
                                borderRight: `1px solid ${highlightChannel.color}55`,
                            }}
                        />
                        <div
                            className="absolute top-0 bottom-0 border-l border-dashed pointer-events-none"
                            style={{
                                left: `${chToPercent(highlightChannel.centerCh)}%`,
                                borderColor: highlightChannel.color,
                            }}
                        />
                    </>
                )}

                {/* Hover Crosshair & Readout Pill */}
                {hoverInfo && (
                    <>
                        <div
                            className="absolute top-0 bottom-0 border-l border-white/35 pointer-events-none"
                            style={{ left: hoverInfo.x }}
                        />
                        <div
                            className="absolute top-2 px-2 py-1 rounded bg-surface-1/95 border border-border-strong font-mono text-[10px] text-foreground pointer-events-none shadow-md whitespace-nowrap num-tabular"
                            style={{
                                left: Math.min(Math.max(8, hoverInfo.x + 10), Math.max(8, plotW - 190)),
                            }}
                        >
                            CH {Math.max(1, Math.round(hoverInfo.ch))} · {hoverInfo.freq} MHz ·{" "}
                            <span className="text-primary font-semibold">{hoverInfo.dbm} dBm</span>
                        </div>
                    </>
                )}
            </div>

            {/* Right Border Cap (matches ECharts grid.right = 20px) */}
            <div
                className="absolute top-0 bottom-0 right-0 border-l border-border/60 bg-surface-0/80 pointer-events-none"
                style={{ width: PLOT_RIGHT }}
            />
        </div>
    );
}
