/**
 * Impersonation, Nextcloud's impersonate app (inplace layer, decision
 * `inplace/docs/decisions/nc-impersonate.md`). Starting and ending both
 * answer with a fresh session whose cookies the server sets, so the page
 * reloads to pick up the other account everywhere at once.
 */
import {
	endImpersonation as sdkEnd,
	getImpersonation as sdkGet,
	impersonate as sdkStart
} from '$lib/api/generated/openapi/sdk.gen';
import type { ImpersonatorDto } from '$lib/api/generated/openapi/types.gen';

/** Where the browser goes after a switch; the files view, like Nextcloud. */
export const AFTER_SWITCH = '/';

/** Sign in as `userId`. Throws the server's refusal (404, 403) as is. */
export async function impersonateUser(userId: string): Promise<void> {
	await sdkStart({ body: { user_id: userId }, throwOnError: true });
}

/** Who impersonates the current session, or `null` for an ordinary one. */
export async function currentImpersonator(): Promise<ImpersonatorDto | null> {
	const r = await sdkGet({ throwOnError: true });
	return r.impersonator ?? null;
}

/** Back to the administrator's own session. */
export async function endImpersonation(): Promise<void> {
	await sdkEnd({ throwOnError: true });
}
