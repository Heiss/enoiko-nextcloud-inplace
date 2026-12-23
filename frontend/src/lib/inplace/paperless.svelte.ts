/**
 * Paperless-ngx, Nextcloud's integration_paperless (inplace layer, decision
 * `inplace/docs/decisions/nc-paperless.md`): the account's Paperless address
 * and token, and "Send to Paperless" for a file.
 */
import {
	getPaperless as sdkGet,
	sendToPaperless as sdkSend,
	setPaperless as sdkSet
} from '$lib/api/generated/openapi/sdk.gen';
import type { PaperlessConfigDto } from '$lib/api/generated/openapi/types.gen';

export async function getPaperless(): Promise<PaperlessConfigDto> {
	return sdkGet({ throwOnError: true });
}

/** An empty token keeps the stored one. */
export async function setPaperless(url: string, token: string): Promise<PaperlessConfigDto> {
	const c = await sdkSet({ body: { url: url.trim(), token: token.trim() }, throwOnError: true });
	paperless.configured = Boolean(c.url && c.token_set);
	return c;
}

export async function sendToPaperless(fileId: string): Promise<void> {
	await sdkSend({ path: { file_id: fileId }, throwOnError: true });
}

/**
 * Whether the file menu offers "Send to Paperless": as on Nextcloud, only
 * once address and token are set. Asked once per page load.
 */
class PaperlessState {
	configured = $state(false);
	#asked = false;

	ensure(): void {
		if (this.#asked) return;
		this.#asked = true;
		getPaperless()
			.then((c) => (this.configured = Boolean(c.url && c.token_set)))
			.catch(() => (this.configured = false));
	}
}

export const paperless = new PaperlessState();
