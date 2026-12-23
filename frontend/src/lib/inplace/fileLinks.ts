/**
 * `/f/<file id>`, Nextcloud's link to a file (inplace layer, decision
 * `inplace/docs/decisions/nc-file-links.md`).
 */
import { findNextcloudFile, findNextcloudFolder } from '$lib/api/generated/openapi/sdk.gen';
import type { NextcloudFileDto } from '$lib/api/generated/openapi/types.gen';

/** The page that shows it. A shared file whose folder is closed to the reader
 *  is among what is shared with them. */
export function pageFor({ folder_id, file_id }: NextcloudFileDto): string {
	if (!folder_id) return '/shared-with-me';
	return file_id ? `/files/${folder_id}?file=${file_id}` : `/files/${folder_id}`;
}

/** Nextcloud opens the files app for a number it does not know, or that is
 *  not the reader's to see, without saying which. */
export async function pageForLink(id: string, dir?: string | null): Promise<string> {
	try {
		// The server sends links to a folder by its path here as `/f/dir?dir=…`.
		if (id === 'dir' && dir) {
			return pageFor(await findNextcloudFolder({ query: { dir }, throwOnError: true }));
		}
		if (!/^\d{1,15}$/.test(id)) return '/files';
		return pageFor(await findNextcloudFile({ path: { nc_id: Number(id) }, throwOnError: true }));
	} catch {
		return '/files';
	}
}
