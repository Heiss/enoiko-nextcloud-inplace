/**
 * What one's own photo page shows (inplace layer, decision
 * `inplace/docs/decisions/photo-library.md`): this day in earlier years, the
 * photos put away, and the folders whose photos belong to it.
 */
import {
	archivePhotos,
	listArchivedPhotos,
	listPhotoFolders,
	photosOnThisDay,
	setPhotoFolders
} from '$lib/api/generated/openapi/sdk.gen';
import type { PhotoFolderDto, PhotosOfYearDto } from '$lib/api/generated/openapi/types.gen';
import { i18n } from '$lib/i18n/index.svelte';

export type PhotoFolder = PhotoFolderDto;
export type PhotosOfYear = PhotosOfYearDto;

/** The server takes this many files at once. */
const MOST_FILES = 1000;
/** And answers with this many. */
export const ARCHIVE_PAGE = 500;

/** `2026-12-23` where the reader is, not where the server is. */
export function localDate(now: Date): string {
	const two = (n: number) => String(n).padStart(2, '0');
	return `${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}`;
}

/** "3 years ago", in the language of the page. */
export function yearsAgo(years: number): string {
	return new Intl.RelativeTimeFormat(i18n.locale, { numeric: 'always' }).format(-years, 'year');
}

export async function onThisDay(now: Date): Promise<PhotosOfYear[]> {
	return await photosOnThisDay({ query: { date: localDate(now) }, throwOnError: true });
}

export async function archived(offset: number): Promise<string[]> {
	return await listArchivedPhotos({ query: { offset }, throwOnError: true });
}

/** Put photos away, or with `put` false take them back. */
export async function archive(fileIds: string[], put: boolean): Promise<void> {
	for (let i = 0; i < fileIds.length; i += MOST_FILES) {
		await archivePhotos({
			body: { file_ids: fileIds.slice(i, i + MOST_FILES), archived: put },
			throwOnError: true
		});
	}
}

export async function photoFolders(): Promise<PhotoFolder[]> {
	return await listPhotoFolders({ throwOnError: true });
}

/** None shows the photos of all folders. */
export async function choosePhotoFolders(ids: string[]): Promise<PhotoFolder[]> {
	return await setPhotoFolders({ body: { folder_ids: ids }, throwOnError: true });
}
