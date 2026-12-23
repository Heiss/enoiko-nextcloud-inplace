/**
 * What people say about themselves (inplace layer, decision
 * `inplace/docs/decisions/nc-profile.md`): the fields of one's own profile
 * and the page others see at `/u/<uid>`.
 */
import {
	getOwnProfile,
	getProfile,
	getPublicProfile,
	updateOwnProfile
} from '$lib/api/generated/openapi/sdk.gen';
import type {
	ChangeProfileFieldDto,
	OwnProfileDto,
	ProfileFieldDto,
	PublicProfileDto
} from '$lib/api/generated/openapi/types.gen';

export async function loadOwnProfile(): Promise<OwnProfileDto> {
	return getOwnProfile({ throwOnError: true });
}

export async function saveOwnProfile(fields: ChangeProfileFieldDto[]): Promise<OwnProfileDto> {
	return updateOwnProfile({ body: { fields }, throwOnError: true });
}

/** What `uid` shows: to people with an account, or to everybody. */
export async function loadProfile(uid: string, signedIn: boolean): Promise<PublicProfileDto> {
	const load = signedIn ? getProfile : getPublicProfile;
	return load({ path: { uid }, throwOnError: true });
}

/** The page someone's profile is on. */
export const profilePath = (uid: string) => `/u/${encodeURIComponent(uid)}`;

/** What is different in `after`, as the server takes it. */
export function changesOf(before: ProfileFieldDto[], after: ProfileFieldDto[]) {
	const changes: ChangeProfileFieldDto[] = [];
	for (const field of after) {
		const old = before.find((f) => f.name === field.name);
		const change: ChangeProfileFieldDto = { name: field.name };
		if (field.value !== old?.value) change.value = field.value;
		if (field.scope !== old?.scope) change.scope = field.scope;
		if (field.visibility && field.visibility !== old?.visibility)
			change.visibility = field.visibility;
		if (Object.keys(change).length > 1) changes.push(change);
	}
	return changes;
}

/** Profile fields are links the owner typed: only what a page may open. */
export const isSafeLink = (target: string) => /^(https?:\/\/|mailto:|tel:\+?\d)/i.test(target);
