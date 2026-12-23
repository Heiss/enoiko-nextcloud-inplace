import { afterEach, describe, expect, it, vi } from 'vitest';
import { SUPPORTED_LOCALES, initI18n, t } from '$lib/i18n/index.svelte';
import { layerStrings } from './strings';

const holes = (s: string) => (s.match(/\{\{[^}]+\}\}/g) ?? []).sort();

describe('the strings of the layer', () => {
	afterEach(() => vi.restoreAllMocks());

	// `scripts/check-locales.mjs` only sees upstream's files.
	it('are there with the same placeholders in every locale', async () => {
		const english = await layerStrings('en');
		expect(Object.keys(english).length).toBeGreaterThan(100);
		for (const locale of SUPPORTED_LOCALES) {
			const strings = await layerStrings(locale);
			expect(Object.keys(strings).sort(), locale).toEqual(Object.keys(english).sort());
			for (const [key, text] of Object.entries(strings)) {
				expect(holes(text), `${key} in ${locale}`).toEqual(holes(english[key]));
			}
		}
	});

	it('are laid over those of upstream', async () => {
		vi.spyOn(globalThis, 'fetch').mockImplementation(
			async () => new Response(JSON.stringify({ photos: { tab_moments: 'Moments' } }))
		);
		await initI18n();
		expect(t('photos.tab_moments')).toBe('Moments');
		expect(t('photos.album.new')).toBe((await layerStrings('en'))['photos.album.new']);
	});

	it('are empty for a locale nobody translated', async () => {
		expect(await layerStrings('xx')).toEqual({});
	});
});
