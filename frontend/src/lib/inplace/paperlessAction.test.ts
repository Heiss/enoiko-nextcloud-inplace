import { it, expect, vi, beforeEach } from 'vitest';

vi.mock('$lib/api/generated/openapi/sdk.gen', () => ({
	getPaperless: vi.fn(),
	setPaperless: vi.fn(),
	sendToPaperless: vi.fn()
}));

import { getPaperless, sendToPaperless } from '$lib/api/generated/openapi/sdk.gen';
import { paperlessEntry } from './paperlessAction';
import { paperless } from './paperless.svelte';

beforeEach(() => {
	vi.clearAllMocks();
	paperless.configured = false;
});

// Regression guard: Nextcloud offers "Send to Paperless" only once address
// and token are set; offered earlier, every click would end in an error.
it('is offered only once Paperless is configured, and sends the file', async () => {
	vi.mocked(getPaperless).mockResolvedValue({ url: 'https://p.example', token_set: true } as never);
	expect(paperlessEntry('f1', vi.fn())).toBeNull();
	await vi.waitFor(() => expect(paperless.configured).toBe(true));
	const close = vi.fn();
	const entry = paperlessEntry('f1', close);
	expect(entry?.key).toBe('paperless');
	vi.mocked(sendToPaperless).mockResolvedValue(undefined as never);
	entry?.onselect?.();
	expect(close).toHaveBeenCalled();
	expect(sendToPaperless).toHaveBeenCalledWith({ path: { file_id: 'f1' }, throwOnError: true });
});
