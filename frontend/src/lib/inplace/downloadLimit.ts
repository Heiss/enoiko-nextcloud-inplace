/**
 * What someone typed as a link's download limit: a whole number from 1,
 * `null` for none, `undefined` for something else.
 */
export function limitFrom(typed: string): number | null | undefined {
	const text = typed.trim();
	if (!text) return null;
	const n = /^\d+$/.test(text) ? Number(text) : 0;
	return n >= 1 && n <= 0xffffffff ? n : undefined;
}
