import { describe, expect, it, vi } from 'vitest';

vi.mock('$lib/i18n/index.svelte', () => ({ t: (_key: string, fallback: string) => fallback }));
vi.mock('$lib/stores/ui.svelte', () => ({ ui: { notify: vi.fn() } }));

import { errorMessage } from '$lib/utils/errors';

describe('errorMessage', () => {
	// The generated client throws the parsed error body, not an Error. The
	// layer's cards and pages showed "[object Object]" for every refusal.
	it('reads the error body the generated client throws', () => {
		const body = { status: '404 Not Found', message: 'no such row', error: 'no such row' };
		expect(errorMessage({ ...body, error_type: 'NotFound' })).toBe('That item no longer exists.');
		expect(errorMessage({ ...body, error_type: 'Unheard' })).toBe('no such row');
	});
});
