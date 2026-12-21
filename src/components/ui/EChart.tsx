/**
 * Native React 19 + tree-shaken Apache ECharts 6 wrapper.
 *
 * Imports LineChart + ScatterChart (for clickable AP peak markers & labels) +
 * Grid/Tooltip/MarkLine/MarkPoint + CanvasRenderer to keep WebKitGTK startup light.
 */

import { useEffect, useRef } from "react";
import * as echarts from "echarts/core";
import {
    LineChart,
    ScatterChart,
    type LineSeriesOption,
    type ScatterSeriesOption,
} from "echarts/charts";
import {
    GridComponent,
    TooltipComponent,
    MarkLineComponent,
    type GridComponentOption,
    type TooltipComponentOption,
    type MarkLineComponentOption,
} from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";

echarts.use([
    LineChart,
    ScatterChart,
    GridComponent,
    TooltipComponent,
    MarkLineComponent,
    CanvasRenderer,
]);

export type AetherChartOption = echarts.ComposeOption<
    | LineSeriesOption
    | ScatterSeriesOption
    | GridComponentOption
    | TooltipComponentOption
    | MarkLineComponentOption
>;

export interface ChartClickPayload {
    seriesId?: string;
    seriesName?: string;
    name?: string;
    data?: unknown;
}

export interface EChartProps {
    option: AetherChartOption;
    className?: string;
    notMerge?: boolean;
    replaceMerge?: string | string[];
    onSeriesClick?: (params: ChartClickPayload) => void;
    /** Fallback click anywhere in the Cartesian plot area returning `[xValue, yValue]`. */
    onPlotClick?: (coords: [number, number]) => void;
}

export function EChart({
    option,
    className = "w-full h-full",
    notMerge = false,
    replaceMerge,
    onSeriesClick,
    onPlotClick,
}: EChartProps) {
    const containerRef = useRef<HTMLDivElement | null>(null);
    const chartRef = useRef<echarts.ECharts | null>(null);
    const clickHandlerRef = useRef(onSeriesClick);
    const plotClickRef = useRef(onPlotClick);
    clickHandlerRef.current = onSeriesClick;
    plotClickRef.current = onPlotClick;

    useEffect(() => {
        const el = containerRef.current;
        if (!el) return;

        const instance = echarts.init(el, undefined, {
            renderer: "canvas",
        });
        chartRef.current = instance;

        let handledBySeries = false;
        const handleClick = (params: ChartClickPayload) => {
            handledBySeries = true;
            clickHandlerRef.current?.(params);
        };
        instance.on("click", handleClick as never);

        const zr = instance.getZr();
        const handleZrClick = (event: { offsetX: number; offsetY: number }) => {
            if (handledBySeries) {
                handledBySeries = false;
                return;
            }
            if (!plotClickRef.current) return;
            const point: [number, number] = [event.offsetX, event.offsetY];
            if (!instance.containPixel("grid", point)) return;
            const dataCoords = instance.convertFromPixel({ gridIndex: 0 }, point);
            if (Array.isArray(dataCoords) && dataCoords.length >= 2) {
                plotClickRef.current([Number(dataCoords[0]), Number(dataCoords[1])]);
            }
        };
        zr.on("click", handleZrClick);

        let rafId: number | null = null;
        const resizeObserver = new ResizeObserver(() => {
            if (rafId !== null) cancelAnimationFrame(rafId);
            rafId = requestAnimationFrame(() => {
                if (chartRef.current && !chartRef.current.isDisposed()) {
                    chartRef.current.resize();
                }
            });
        });
        resizeObserver.observe(el);

        return () => {
            if (rafId !== null) cancelAnimationFrame(rafId);
            resizeObserver.disconnect();
            instance.off("click", handleClick as never);
            zr.off("click", handleZrClick);
            instance.dispose();
            chartRef.current = null;
        };
    }, []);

    useEffect(() => {
        const instance = chartRef.current;
        if (!instance || instance.isDisposed()) return;

        instance.setOption(option, {
            notMerge,
            replaceMerge,
            lazyUpdate: true,
        });
    }, [option, notMerge, replaceMerge]);

    return <div ref={containerRef} className={className} />;
}
