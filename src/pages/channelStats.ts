/** The bridge deliberately never receives device identifiers. */
type Sample = { channel: number; frequency_mhz: number; timestamp_ms: number; rssi: number };
export type ChannelStat = { channel: number; count: number; strongest: number; last: number };

export function bandOf(mhz: number) {
    if (mhz >= 2412 && mhz <= 2484) return '2.4';
    if (mhz >= 4900 && mhz < 5925) return '5';
    if (mhz >= 5925 && mhz <= 7125) return '6';
    return undefined;
}

export function summarize(samples: Iterable<Sample>, now: number): ChannelStat[] {
    const byChannel = new Map<number, ChannelStat>();
    for (const {channel, frequency_mhz, timestamp_ms, rssi} of samples) {
        if (!Number.isInteger(channel) || channel < 1 || channel > 14) continue;
        if (frequency_mhz !== (channel === 14 ? 2484 : 2407 + 5 * channel)) continue;
        if (!Number.isSafeInteger(timestamp_ms) || timestamp_ms > now || now - timestamp_ms > 15000) continue;
        if (!Number.isInteger(rssi) || rssi >= 0 || rssi < -127) continue;
        const old = byChannel.get(channel);
        byChannel.set(channel, {channel, count: (old?.count ?? 0) + 1,
            strongest: Math.max(old?.strongest ?? -127, rssi),
            last: Math.max(old?.last ?? 0, timestamp_ms)});
    }
    return Array.from(byChannel.values()).sort((a,b) => a.channel - b.channel);
}
