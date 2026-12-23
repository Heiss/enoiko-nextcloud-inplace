import { beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';

vi.mock('$lib/api/generated/openapi/sdk.gen', () => ({
	archivePhotos: vi.fn(async () => undefined),
	listArchivedPhotos: vi.fn(async () => ['a', 'b']),
	listPhotoFolders: vi.fn(async () => []),
	photosOnThisDay: vi.fn(async () => []),
	setPhotoFolders: vi.fn(async () => [])
}));
vi.mock('$lib/api/endpoints/photos', () => ({ fetchFileMetadata: vi.fn() }));
vi.mock('$lib/api/endpoints/files', () => ({ fileThumbnailUrl: (id: string) => `/thumb/${id}` }));

import { archivePhotos, photosOnThisDay } from '$lib/api/generated/openapi/sdk.gen';
import OnThisDay from './OnThisDay.svelte';
import PhotoArchive from './PhotoArchive.svelte';
import { archive, localDate, yearsAgo } from './photoLibrary';

beforeEach(() => vi.clearAllMocks());

it('asks for the day of the reader', () => {
	// `toISOString()` would say the day before, east of Greenwich.
	expect(localDate(new Date(2026, 0, 5, 0, 30))).toBe('2026-01-05');
	expect(yearsAgo(1)).toBe('1 year ago');
	expect(yearsAgo(3)).toBe('3 years ago');
});

it('sends no more photos at once than the server takes', async () => {
	await archive(
		Array.from({ length: 1001 }, (_, i) => `${i}`),
		true
	);
	const sent = vi.mocked(archivePhotos).mock.calls.map(([o]) => o.body.file_ids.length);
	expect(sent).toEqual([1000, 1]);
});

it('takes a photo back out of the archive', async () => {
	const onrestored = vi.fn();
	render(PhotoArchive, { onrestored });
	await fireEvent.click(await screen.findByTestId('photo-restore-a'));
	await waitFor(() => expect(onrestored).toHaveBeenCalled());
	expect(vi.mocked(archivePhotos).mock.calls[0]?.[0].body).toEqual({
		file_ids: ['a'],
		archived: false
	});
	expect(screen.queryByTestId('photo-archived-a')).toBeNull();
	expect(screen.getByTestId('photo-archived-b')).toBeTruthy();
});

it('shows a card for each year with photos, and nothing without any', async () => {
	const { unmount } = render(OnThisDay, { ondelete: vi.fn() });
	await waitFor(() => expect(photosOnThisDay).toHaveBeenCalled());
	expect(screen.queryByText('On this day')).toBeNull();
	unmount();

	vi.mocked(photosOnThisDay).mockResolvedValueOnce([
		{ years_ago: 1, file_ids: ['x'] },
		{ years_ago: 4, file_ids: ['y', 'z'] }
	] as never);
	render(OnThisDay, { ondelete: vi.fn() });
	expect((await screen.findByTestId('on-this-day-1')).textContent).toContain('1 year ago');
	expect(screen.getByTestId('on-this-day-4').querySelector('img')?.getAttribute('src')).toBe(
		'/thumb/y'
	);
});
