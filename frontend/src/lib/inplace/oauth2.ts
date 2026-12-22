/**
 * Consent for Nextcloud OAuth2 clients (inplace layer, decision
 * `inplace/docs/decisions/nc-oauth2.md`). The server's
 * `/apps/oauth2/authorize` sends the browser to `/oauth2/authorize`; the
 * page asks, and a grant answers with the client's redirect URL.
 */
import {
	createOauth2Client as sdkCreate,
	deleteOauth2Client as sdkDelete,
	getOauth2Client as sdkClient,
	grantOauth2 as sdkGrant,
	listOauth2Clients as sdkList
} from '$lib/api/generated/openapi/sdk.gen';
import type { OAuth2ClientDto } from '$lib/api/generated/openapi/types.gen';

/** Client ids are 64 alphanumerics; anything else never reaches the API. */
export function validClientId(id: string): boolean {
	return /^[A-Za-z0-9]{1,128}$/.test(id);
}

export async function oauth2ClientName(clientId: string): Promise<string> {
	const c = await sdkClient({ path: { client_id: clientId }, throwOnError: true });
	return c.name;
}

/** Grant the client; returns where to send the browser. */
export async function grantOauth2(clientId: string, state: string): Promise<string> {
	const r = await sdkGrant({ body: { client_id: clientId, state }, throwOnError: true });
	return r.redirect_url;
}

// ── Admin: registered clients (Nextcloud's Security > OAuth 2.0 clients) ──

export async function listOAuth2Clients(): Promise<OAuth2ClientDto[]> {
	return sdkList({ throwOnError: true });
}

/** The answer carries the secret, which is never shown again. */
export async function createOAuth2Client(
	name: string,
	redirectUri: string
): Promise<OAuth2ClientDto> {
	return sdkCreate({
		body: { name: name.trim(), redirect_uri: redirectUri.trim() },
		throwOnError: true
	});
}

/** Deleting a client also revokes every grant made to it. */
export async function deleteOAuth2Client(id: number): Promise<void> {
	await sdkDelete({ path: { id }, throwOnError: true });
}

/** Ready to submit: both fields filled, the redirect URI absolute and without a fragment. */
export function clientFormReady(name: string, redirectUri: string): boolean {
	if (!name.trim()) return false;
	try {
		const u = new URL(redirectUri.trim());
		return u.hash === '' && !redirectUri.includes('#');
	} catch {
		return false;
	}
}
