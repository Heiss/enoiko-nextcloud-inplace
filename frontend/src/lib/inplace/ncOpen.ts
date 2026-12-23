/**
 * Nextcloud's web addresses of files and folders (inplace layer, decision
 * `inplace/docs/decisions/nc-web-links.md`): `/index.php/f/<id>` and
 * `/apps/files/?dir=…` redirect to `/nextcloud/open`, which asks where the
 * item is and goes there.
 */
import { locate } from '$lib/api/generated/openapi/sdk.gen';
import type { LocationDto } from '$lib/api/generated/openapi/types.gen';

/** The question for the server, from `/nextcloud/open`'s parameters. */
export function query(params: URLSearchParams): { fileid?: number; dir?: string } | null {
	const raw = params.get('fileid');
	const fileid = raw && /^\d+$/.test(raw) ? Number(raw) : undefined;
	const dir = params.get('dir') || undefined;
	if (fileid === undefined && dir === undefined) return null;
	return { fileid, dir };
}

/** The web client's address of a located item. */
export function target(loc: LocationDto, openFile: boolean): string {
	const folder = `/files/${encodeURIComponent(loc.folder_id)}`;
	return loc.file_id && openFile ? `${folder}?file=${encodeURIComponent(loc.file_id)}` : folder;
}

export async function locateItem(q: { fileid?: number; dir?: string }): Promise<LocationDto> {
	return locate({ query: q, throwOnError: true });
}
