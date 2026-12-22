import { it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, fireEvent, screen } from '@testing-library/svelte';

vi.mock('$lib/api/endpoints/photos', () => ({ searchPhotos: vi.fn(), fetchFileMetadata: vi.fn() }));
vi.mock('$lib/api/endpoints/files', () => ({
	fileThumbnailUrl: (id: string) => `/thumb/${id}`,
	thumbSizeForView: () => 'preview' as const
}));

import { searchPhotos } from '$lib/api/endpoints/photos';
import PhotoSearch from './PhotoSearch.svelte';

const search = vi.mocked(searchPhotos);

beforeEach(() => {
	vi.clearAllMocks();
	vi.useFakeTimers();
});
afterEach(() => vi.useRealTimers());

async function type(text: string) {
	await fireEvent.input(screen.getByTestId('photo-search-input'), { target: { value: text } });
}

it('asks once typing pauses and keeps the order of the answer', async () => {
	search.mockResolvedValue(['b', 'a']);
	render(PhotoSearch);
	await type('str');
	await vi.advanceTimersByTimeAsync(100);
	await type('strand ');
	await vi.advanceTimersByTimeAsync(400);

	expect(search).toHaveBeenCalledTimes(1);
	expect(search.mock.calls[0]?.[0]).toBe('strand');
	const hits = screen.getAllByTestId(/^photo-search-hit-/).map((e) => e.dataset.testid);
	expect(hits).toEqual(['photo-search-hit-b', 'photo-search-hit-a']);
});

it('drops an answer that a newer query has overtaken', async () => {
	let slow: (ids: string[]) => void = () => {};
	search.mockImplementationOnce(() => new Promise((resolve) => (slow = resolve)));
	search.mockResolvedValueOnce(['new']);
	render(PhotoSearch);
	await type('one');
	await vi.advanceTimersByTimeAsync(400);
	await type('two');
	await vi.advanceTimersByTimeAsync(400);
	slow(['old']);
	await vi.advanceTimersByTimeAsync(0);

	expect(screen.getByTestId('photo-search-hit-new')).toBeTruthy();
	expect(screen.queryByTestId('photo-search-hit-old')).toBeNull();
});

it('says so when nothing matches, and only then', async () => {
	search.mockResolvedValue([]);
	render(PhotoSearch);
	expect(screen.queryByText('No matching photos')).toBeNull();
	await type('xqzvw');
	await vi.advanceTimersByTimeAsync(400);
	expect(screen.getByText('No matching photos')).toBeTruthy();
	await type('');
	expect(screen.queryByText('No matching photos')).toBeNull();
});
