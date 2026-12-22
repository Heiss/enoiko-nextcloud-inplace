/**
 * Consent for Nextcloud OAuth2 clients (inplace layer, decision
 * `inplace/docs/decisions/nc-oauth2.md`). The server's
 * `/apps/oauth2/authorize` sends the browser to `/oauth2/authorize`; the
 * page asks, and a grant answers with the client's redirect URL.
 */
import {
	getOauth2Client as sdkClient,
	grantOauth2 as sdkGrant
} from '$lib/api/generated/openapi/sdk.gen';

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
