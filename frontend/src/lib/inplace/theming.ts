/**
 * The instance's own name, colours and pictures, as the Nextcloud apps show
 * them (inplace layer, decision `inplace/docs/decisions/nc-theming.md`).
 */
import { apiJson } from '$lib/api/client';
import { deleteThemingImage, getTheming, putTheming } from '$lib/api/generated/openapi/sdk.gen';
import type { ThemingDto, ThemingStateDto } from '$lib/api/generated/openapi/types.gen';
import { withBase } from '$lib/utils/appPath';

export type Picture = 'logo' | 'background';

export const PICTURE_TYPES = 'image/svg+xml,image/png,image/jpeg,image/gif,image/webp';

export function loadTheming(): Promise<ThemingStateDto> {
	return getTheming({ throwOnError: true });
}

export function saveTheming(settings: ThemingDto): Promise<ThemingStateDto> {
	return putTheming({ body: settings, throwOnError: true });
}

export function uploadPicture(kind: Picture, file: Blob): Promise<ThemingStateDto> {
	return apiJson<ThemingStateDto>(`/api/admin/nextcloud/theming/${kind}`, {
		method: 'PUT',
		headers: { 'Content-Type': 'application/octet-stream' },
		body: file
	});
}

export function removePicture(kind: Picture): Promise<ThemingStateDto> {
	return deleteThemingImage({ path: { kind }, throwOnError: true });
}

/** Where a set picture is; the revision makes a new one show at once. */
export function pictureUrl(kind: Picture, revision: number): string {
	return withBase(`/apps/theming/image/${kind}?v=${revision}`);
}
