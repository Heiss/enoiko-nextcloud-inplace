/**
 * Photo albums (inplace layer, decision
 * `inplace/docs/decisions/nc-photo-albums.md`): the albums the Nextcloud apps
 * show too.
 */
import { withBase } from '$lib/api/client';
import {
	addAlbumPhotos as sdkAdd,
	createAlbum as sdkCreate,
	deleteAlbum as sdkDelete,
	listAlbumPhotos as sdkPhotos,
	listAlbums as sdkList,
	removeAlbumPhoto as sdkRemove,
	shareAlbum as sdkShare,
	updateAlbum as sdkUpdate
} from '$lib/api/generated/openapi/sdk.gen';
import type {
	AddedAlbumPhotosDto,
	AlbumCollaboratorDto,
	AlbumPhotoDto,
	AlbumPhotoSize,
	PhotoAlbumDto,
	UpdateAlbumDto
} from '$lib/api/generated/openapi/types.gen';
import type { FileItem } from '$lib/api/types';
import { minimalPhotoItem } from '$lib/utils/media';

export type Album = PhotoAlbumDto;
export type AlbumCollaborator = AlbumCollaboratorDto;
export type AlbumPhoto = AlbumPhotoDto;

/** The server takes this many files at once. */
const MOST_ADDED = 1000;

export async function listAlbums(): Promise<Album[]> {
	return await sdkList({ throwOnError: true });
}

export async function createAlbum(name: string): Promise<Album> {
	return await sdkCreate({ body: { name }, throwOnError: true });
}

export async function updateAlbum(id: number, changes: UpdateAlbumDto): Promise<Album> {
	return await sdkUpdate({ path: { id }, body: changes, throwOnError: true });
}

/** Delete an album of one's own, or leave someone else's. */
export async function deleteAlbum(id: number): Promise<void> {
	await sdkDelete({ path: { id }, throwOnError: true });
}

export async function albumPhotos(id: number): Promise<AlbumPhoto[]> {
	return await sdkPhotos({ path: { id }, throwOnError: true });
}

export async function addToAlbum(id: number, fileIds: string[]): Promise<AddedAlbumPhotosDto> {
	const sum = { added: 0, refused: 0 };
	for (let i = 0; i < fileIds.length; i += MOST_ADDED) {
		const file_ids = fileIds.slice(i, i + MOST_ADDED);
		const done = await sdkAdd({ path: { id }, body: { file_ids }, throwOnError: true });
		sum.added += done.added;
		sum.refused += done.refused;
	}
	return sum;
}

export async function removeFromAlbum(id: number, fileId: string): Promise<void> {
	await sdkRemove({ path: { id, file_id: fileId }, throwOnError: true });
}

/** Share with exactly these. The server chooses the token of a new link. */
export async function shareAlbum(
	id: number,
	collaborators: Pick<AlbumCollaborator, 'kind' | 'id'>[]
): Promise<Album> {
	const body = {
		collaborators: collaborators.map((c) =>
			c.kind === 'link' ? { kind: c.kind } : { kind: c.kind, id: c.id }
		)
	};
	return await sdkShare({ path: { id }, body, throwOnError: true });
}

/** A photo by way of its album: the file itself may be closed to the viewer. */
export function albumPhotoUrl(album: number, fileId: string, size: AlbumPhotoSize): string {
	return withBase(`/api/photos/albums/${album}/photos/${fileId}/content?size=${size}`);
}

/** The page behind an album's public link. */
export function publicAlbumUrl(token: string): string {
	return withBase(`/apps/photos/public/${encodeURIComponent(token)}`);
}

/** As the lightbox takes it. */
export function lightboxItem(p: AlbumPhoto): FileItem {
	return {
		...minimalPhotoItem(p.file_id),
		name: p.name,
		mime_type: p.mime_type,
		size: p.size,
		sort_date: p.taken_at
	};
}
