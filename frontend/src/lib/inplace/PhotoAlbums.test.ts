import { it, expect, vi, beforeEach } from 'vitest';
import { render, fireEvent, screen } from '@testing-library/svelte';

vi.mock('./albums', async (actual) => ({
	...(await actual<typeof import('./albums')>()),
	listAlbums: vi.fn(),
	albumPhotos: vi.fn(),
	removeFromAlbum: vi.fn(),
	shareAlbum: vi.fn()
}));
vi.mock('$lib/api/endpoints/recipients', () => ({ searchRecipients: vi.fn() }));

import { searchRecipients } from '$lib/api/endpoints/recipients';
import { serverConfig } from '$lib/stores/serverConfig.svelte';
import { albumPhotos, listAlbums, removeFromAlbum, shareAlbum, type Album } from './albums';
import PhotoAlbums from './PhotoAlbums.svelte';

const mine: Album = {
	id: 7,
	name: 'Tour',
	location: '',
	own: true,
	owner_name: 'Alice',
	photo_count: 1,
	cover: 'f1',
	collaborators: [{ kind: 'user', id: 'u1', label: 'Bob' }]
};
const photo = {
	file_id: 'f1',
	name: 'a.jpg',
	mime_type: 'image/jpeg',
	size: 1,
	taken_at: '2026-01-02T03:04:05Z',
	added_by_me: false
};

beforeEach(() => {
	vi.clearAllMocks();
	vi.mocked(albumPhotos).mockResolvedValue([photo]);
});

async function openAlbum(album: Album) {
	vi.mocked(listAlbums).mockResolvedValue([album]);
	render(PhotoAlbums);
	await fireEvent.click(await screen.findByTestId('album-card'));
	await screen.findByTestId('album-photo-f1');
}

it('shows photos by way of the album, in the lightbox too', async () => {
	// The files of other people answer 404 at `/api/files/…`.
	await openAlbum(mine);
	const through = '/api/photos/albums/7/photos/f1/content?size=';
	expect(document.querySelector('.album-photos img')?.getAttribute('src')).toBe(
		`${through}preview`
	);
	await fireEvent.click(screen.getByTestId('album-photo-f1'));
	const box = screen.getByTestId('photo-lightbox');
	expect(box.querySelector('img')?.getAttribute('src')).toBe(`${through}large`);
	expect(screen.queryByTestId('photo-lightbox-delete-btn')).toBeNull();
});

it('leaves the album itself to its owner', async () => {
	await openAlbum({ ...mine, own: false, collaborators: [] });
	expect(screen.queryByTestId('album-share-btn')).toBeNull();
	expect(screen.queryByTestId('album-edit-btn')).toBeNull();
	expect(screen.getByTestId('album-delete-btn').textContent).toContain('Leave album');
});

it('takes a photo out of the album', async () => {
	await openAlbum(mine);
	await fireEvent.click(screen.getByTestId('album-remove-f1'));
	expect(removeFromAlbum).toHaveBeenCalledWith(7, 'f1');
	expect(await screen.findByText('No photos yet')).toBeTruthy();
});

it('keeps whom the album is shared with when it adds someone', async () => {
	// The server takes the whole list: leaving one out ends their share, and
	// removes the photos they added.
	serverConfig.features.sharing = true;
	vi.mocked(searchRecipients).mockResolvedValue([
		{ type: 'user', id: 'u1', label: 'Bob' },
		{ type: 'group', id: 'g1', label: 'Team' },
		{ type: 'email', id: 'x@example.org', label: 'x@example.org' }
	]);
	vi.mocked(shareAlbum).mockResolvedValue(mine);
	await openAlbum(mine);
	await fireEvent.click(screen.getByTestId('album-share-btn'));
	await fireEvent.input(screen.getByTestId('album-share-search'), { target: { value: 'te' } });
	const hits = await screen.findAllByTestId('album-share-hit');
	expect(hits.map((h) => h.textContent?.trim())).toEqual(['Team']);
	await fireEvent.click(hits[0]!);
	const [id, all] = vi.mocked(shareAlbum).mock.calls[0]!;
	expect(id).toBe(7);
	expect(all.map((c) => [c.kind, c.id])).toEqual([
		['user', 'u1'],
		['group', 'g1']
	]);
});
