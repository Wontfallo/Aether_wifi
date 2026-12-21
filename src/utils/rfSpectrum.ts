/**
 * RF Spectrum Math, OFDM Spectral Mask Shaping, and Raw-Packet PSD Synthesizer.
 *
 * Converts raw 802.11 packet observations (`SpectrumBin`) + active AP metadata
 * into realistic OFDM channel domes, linear-domain RF power spectral density
 * sweeps, and non-overlapping peak labels.
 */

import type { BeaconFrame } from "../types/capture";
import type { TimedSpectrumBin } from "../hooks/useBeaconCapture";
import { bandOf } from "../pages/channelStats";

export type RfBand = "2.4" | "5" | "6";

export interface BandAxisConfig {
    band: RfBand;
    label: string;
    minCh: number;
    maxCh: number;
    tickInterval: number;
    gridSamples: number;
    defaultHalfWidthCh: number;
}

export const BAND_AXES: Record<RfBand, BandAxisConfig> = {
    "2.4": {
        band: "2.4",
        label: "2.4 GHz",
        minCh: -1.5,
        maxCh: 15.5,
        tickInterval: 1,
        gridSamples: 180,
        defaultHalfWidthCh: 2.0,
    },
    "5": {
        band: "5",
        label: "5 GHz",
        minCh: 32,
        maxCh: 178,
        tickInterval: 8,
        gridSamples: 220,
        defaultHalfWidthCh: 2.0,
    },
    "6": {
        band: "6",
        label: "6 GHz",
        minCh: 0,
        maxCh: 236,
        tickInterval: 16,
        gridSamples: 220,
        defaultHalfWidthCh: 4.0,
    },
};

export const SPECTRUM_FLOOR_DBM = -100;
export const SPECTRUM_CEIL_DBM = -20;

// High-contrast, distinct oscilloscope trace palette
export const TRACE_PALETTE = [
    "#18E0C0", // Phosphor Teal
    "#38BDF8", // Sky Blue
    "#22C55E", // Signal Emerald
    "#F59E0B", // Calibration Amber
    "#A78BFA", // Soft Violet
    "#FB7185", // Thermal Coral
    "#2DD4BF", // Seafoam
    "#60A5FA", // Cerulean
    "#FBBF24", // Gold
    "#E879F9", // Magenta-Orchid
    "#4ADE80", // Mint
    "#F97316", // Signal Orange
];

export function colorForBssid(bssid: string): string {
    let hash = 0;
    for (let i = 0; i < bssid.length; i++) {
        hash = (hash * 31 + bssid.charCodeAt(i)) | 0;
    }
    return TRACE_PALETTE[Math.abs(hash) % TRACE_PALETTE.length];
}

/**
 * Convert an AP's channel + bandwidth (20/40/80/160 MHz) into channel-axis geometry.
 * Every 1 channel index step equals 5 MHz across 2.4, 5, and 6 GHz bands.
 */
export function getApGeometry(ap: BeaconFrame): {
    centerCh: number;
    halfWidthCh: number;
    widthMhz: number;
} {
    const widthMhz = ap.channel_width_mhz && ap.channel_width_mhz >= 20 ? ap.channel_width_mhz : 20;
    const centerCh = ap.center_channel && ap.center_channel > 0 ? ap.center_channel : ap.channel;
    // 20 MHz = 4 channels wide (+/- 2.0), 40 MHz = +/- 4.0, 80 MHz = +/- 8.0, 160 MHz = +/- 16.0
    const halfWidthCh = Math.max(1.8, widthMhz / 10);
    return { centerCh, halfWidthCh, widthMhz };
}

/**
 * Convert channel index to approximate center frequency in MHz for tooltips.
 */
export function channelToFreqApprox(ch: number, band: RfBand): number {
    if (band === "2.4") {
        if (Math.round(ch) === 14) return 2484;
        return Math.round(2407 + ch * 5);
    }
    if (band === "5") {
        return Math.round(5000 + ch * 5);
    }
    return Math.round(5950 + ch * 5);
}

/**
 * Evaluate a realistic flat-topped 802.11 OFDM spectral mask at normalized offset u in [-1, 1].
 * Returns attenuation gain in [0, 1]: flat rounded crown across |u| <= 0.55, steep skirt roll-off outside.
 */
export function ofdmMaskGain(u: number): number {
    const a = Math.abs(u);
    if (a >= 1) return 0;
    if (a <= 0.45) {
        // Gentle rounded OFDM carrier plateau (97%..100%)
        return 1 - 0.03 * Math.pow(a / 0.45, 2);
    }
    // Steep cosine roll-off from |u| = 0.45 to 1.0
    const t = (a - 0.45) / 0.55;
    return 0.97 * 0.5 * (1 + Math.cos(Math.PI * t));
}

/**
 * Build a smooth flat-topped OFDM dome curve `[channel, dBm][]` for ECharts.
 * Anchored at SPECTRUM_FLOOR_DBM (-100) on both skirts so `areaStyle: { origin: 'start' }`
 * cleanly shades UNDER the arch.
 */
export function buildOfdmArch(
    centerCh: number,
    rssi: number,
    halfWidthCh: number
): [number, number][] {
    const floor = SPECTRUM_FLOOR_DBM;
    const peak = Math.max(floor + 2, Math.min(SPECTRUM_CEIL_DBM, rssi));
    const height = peak - floor;

    // 19 evenly distributed points give crisp rounded shoulders without excess geometry
    const offsets = [
        -1.0, -0.92, -0.82, -0.72, -0.62, -0.52, -0.4, -0.26, -0.12,
        0,
        0.12, 0.26, 0.4, 0.52, 0.62, 0.72, 0.82, 0.92, 1.0,
    ];

    return offsets.map((u) => {
        const x = Number((centerCh + u * halfWidthCh).toFixed(2));
        const y = Number((floor + height * ofdmMaskGain(u)).toFixed(1));
        return [x, y];
    });
}

export interface SynthesizedSweep {
    /** `[channelX, powerDbm]` points for ECharts live RF trace */
    points: [number, number][];
    /** Raw float dBm values (length = gridSamples) for direct Waterfall canvas rendering */
    values: Float32Array;
    /** Estimated noise floor in dBm */
    noiseFloorDbm: number;
}

function dbmToMw(dbm: number): number {
    return Math.pow(10, dbm / 10);
}

function mwToDbm(mw: number): number {
    if (mw <= 1e-11) return SPECTRUM_FLOOR_DBM;
    return Math.max(SPECTRUM_FLOOR_DBM, Math.min(SPECTRUM_CEIL_DBM, 10 * Math.log10(mw)));
}

/**
 * Synthesize a continuous RF Power Spectral Density sweep from:
 *  - ALL raw 802.11 packet bins (management, control, AND data traffic)
 *  - Known active AP spectral masks
 *  - Calibrated thermal noise floor
 */
export function synthesizeRfSweep(
    band: RfBand,
    spectrumBins: TimedSpectrumBin[],
    bandBeacons: BeaconFrame[],
    now: number,
    sweepSeed: number,
    isLive: boolean
): SynthesizedSweep {
    const cfg = BAND_AXES[band];
    const n = cfg.gridSamples;
    const span = cfg.maxCh - cfg.minCh;
    const linearPower = new Float64Array(n);

    // Estimate noise floor from Radiotap antenna noise if adapter reports it
    let noiseSum = 0;
    let noiseCount = 0;
    const bandBins = spectrumBins.filter((b) => bandOf(b.frequency_mhz) === band && b.channel > 0);
    for (const bin of bandBins) {
        if (bin.noise_dbm !== null && bin.noise_dbm < -60 && bin.noise_dbm > -115) {
            noiseSum += bin.noise_dbm;
            noiseCount += 1;
        }
    }
    const noiseFloorDbm = noiseCount > 0 ? Math.round(noiseSum / noiseCount) : -96;

    // 1. Seed thermal RF noise floor across the band
    for (let i = 0; i < n; i++) {
        // Deterministic lightweight pseudo-noise shimmer when live so noise floor breathes organically
        const phase = Math.sin(i * 1.73 + sweepSeed * 2.11) * Math.cos(i * 0.61 - sweepSeed * 1.37);
        const jitter = isLive ? phase * 1.35 : 0;
        const floor = Math.max(SPECTRUM_FLOOR_DBM, noiseFloorDbm + jitter);
        linearPower[i] = dbmToMw(floor);
    }

    // Index AP bandwidths by primary channel so raw packets inherit realistic channel width
    const widthByChannel = new Map<number, { centerCh: number; halfWidthCh: number }>();
    for (const ap of bandBeacons) {
        const geom = getApGeometry(ap);
        const existing = widthByChannel.get(ap.channel);
        if (!existing || geom.halfWidthCh > existing.halfWidthCh) {
            widthByChannel.set(ap.channel, {
                centerCh: geom.centerCh,
                halfWidthCh: geom.halfWidthCh,
            });
        }
    }

    // 2. Add raw 802.11 packet RF energy (Mgmt + Data + Ctrl bursts!)
    for (const bin of bandBins) {
        const ageMs = Math.max(0, now - bin.lastSeenMs);
        const decayFactor = Math.max(0, 1 - ageMs / 3500);
        if (decayFactor <= 0.02) continue;

        const geom = widthByChannel.get(bin.channel);
        const centerCh = geom ? geom.centerCh : bin.channel;
        const halfWidth = geom ? geom.halfWidthCh : cfg.defaultHalfWidthCh;

        // Data bursts & dense raw packet activity create lively RF energy peaks
        const activityBoostDb = Math.min(4.5, Math.log2(1 + bin.packet_count + bin.data_count * 2) * 0.85);
        // Smooth decay toward noise floor across channel-hop sweeps
        const baseDbm = bin.peak_dbm * 0.65 + bin.avg_dbm * 0.35 + activityBoostDb;
        const effectiveDbm =
            noiseFloorDbm + (baseDbm - noiseFloorDbm) * Math.pow(decayFactor, 0.7);

        const startIdx = Math.max(0, Math.floor(((centerCh - halfWidth - cfg.minCh) / span) * (n - 1)));
        const endIdx = Math.min(n - 1, Math.ceil(((centerCh + halfWidth - cfg.minCh) / span) * (n - 1)));

        for (let i = startIdx; i <= endIdx; i++) {
            const ch = cfg.minCh + (i / (n - 1)) * span;
            const u = (ch - centerCh) / halfWidth;
            const mask = ofdmMaskGain(u);
            if (mask <= 0) continue;

            // Subtle subcarrier ripple across OFDM flat top when raw traffic is active
            const ripple = isLive
                ? Math.sin(i * 2.9 + sweepSeed * 3.7 + bin.channel) * (bin.data_count > 0 ? 1.4 : 0.6)
                : 0;
            const sampleDbm = SPECTRUM_FLOOR_DBM + (effectiveDbm - SPECTRUM_FLOOR_DBM) * mask + ripple * mask;
            linearPower[i] += dbmToMw(sampleDbm);
        }
    }

    // 3. Blend persistent beacon carrier energy so steady APs remain visible between hops
    for (const ap of bandBeacons) {
        const ageMs = Math.max(0, now - ap.timestamp_ms);
        if (ageMs > 30_000) continue;
        const freshness = Math.max(0.35, 1 - ageMs / 30_000);
        const { centerCh, halfWidthCh } = getApGeometry(ap);
        // Keep beacon baseline slightly below active raw bursts so real traffic pops above it
        const carrierDbm = noiseFloorDbm + (ap.rssi - 1.5 - noiseFloorDbm) * freshness;

        const startIdx = Math.max(0, Math.floor(((centerCh - halfWidthCh - cfg.minCh) / span) * (n - 1)));
        const endIdx = Math.min(n - 1, Math.ceil(((centerCh + halfWidthCh - cfg.minCh) / span) * (n - 1)));

        for (let i = startIdx; i <= endIdx; i++) {
            const ch = cfg.minCh + (i / (n - 1)) * span;
            const u = (ch - centerCh) / halfWidthCh;
            const mask = ofdmMaskGain(u);
            if (mask <= 0) continue;
            const sampleDbm = SPECTRUM_FLOOR_DBM + (carrierDbm - SPECTRUM_FLOOR_DBM) * mask;
            // Combine via max-blended power so steady carriers don't artificially inflate dBm
            linearPower[i] = Math.max(linearPower[i], dbmToMw(sampleDbm));
        }
    }

    const values = new Float32Array(n);
    const points: [number, number][] = new Array(n);

    for (let i = 0; i < n; i++) {
        const ch = Number((cfg.minCh + (i / (n - 1)) * span).toFixed(2));
        const dbm = Number(mwToDbm(linearPower[i]).toFixed(1));
        values[i] = dbm;
        points[i] = [ch, dbm];
    }

    return { points, values, noiseFloorDbm };
}

/**
 * Find APs whose RF bandwidth overlaps the target AP (co-channel or adjacent interference).
 */
export function findOverlappingAps(
    target: BeaconFrame,
    bandBeacons: BeaconFrame[]
): { coChannel: BeaconFrame[]; adjacent: BeaconFrame[] } {
    const t = getApGeometry(target);
    const tLow = t.centerCh - t.halfWidthCh;
    const tHigh = t.centerCh + t.halfWidthCh;

    const coChannel: BeaconFrame[] = [];
    const adjacent: BeaconFrame[] = [];

    for (const other of bandBeacons) {
        if (other.bssid === target.bssid) continue;
        const o = getApGeometry(other);
        if (other.channel === target.channel || o.centerCh === t.centerCh) {
            coChannel.push(other);
            continue;
        }
        const oLow = o.centerCh - o.halfWidthCh;
        const oHigh = o.centerCh + o.halfWidthCh;
        if (oLow < tHigh && oHigh > tLow) {
            adjacent.push(other);
        }
    }

    return { coChannel, adjacent };
}
