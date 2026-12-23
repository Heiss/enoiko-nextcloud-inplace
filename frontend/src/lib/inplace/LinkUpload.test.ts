import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

const upload = vi.hoisted(() => vi.fn(async (...sent: unknown[]) => void sent));
vi.mock('./linkUploads', async (original) => ({
	...(await original<typeof import('./linkUploads')>()),
	upload
}));

import LinkUpload from './LinkUpload.svelte';

async function choose() {
	const file = new File(['x'], 'a.txt');
	await fireEvent.change(screen.getByTestId('public-share-upload-input'), {
		target: { files: [file] }
	});
}

describe('uploading through a link', () => {
	afterEach(() => {
		cleanup();
		upload.mockClear();
	});

	// The server refuses a file request's uploads without a name; the page
	// would have shown nothing but "Upload failed".
	it('asks for the name a file request needs', async () => {
		render(LinkUpload, { token: 'tok', alone: true, asksName: true });
		await choose();
		expect(upload).not.toHaveBeenCalled();

		const who = screen.getByTestId<HTMLInputElement>('public-share-nickname');
		expect(who.required).toBe(true);
		await fireEvent.input(who, { target: { value: 'Ann' } });
		await choose();
		await waitFor(() => expect(upload).toHaveBeenCalledOnce());
		expect(upload.mock.calls[0]?.at(-1)).toBe('Ann');
	});

	it('takes files without a name elsewhere', async () => {
		render(LinkUpload, { token: 'tok', alone: true });
		await choose();
		await waitFor(() => expect(upload).toHaveBeenCalledOnce());
	});
});
