/**
 * TOTP enrolment for the account page (inplace layer, decision
 * `inplace/docs/decisions/nc-totp.md`). The login page's code field lives
 * in `routes/login/+page.svelte` (seam); this module is the account side.
 */
import {
	confirmTotp as sdkConfirm,
	disableTotp as sdkDisable,
	getTotp as sdkGet,
	regenerateTotpBackupCodes as sdkRegenerate,
	setupTotp as sdkSetup
} from '$lib/api/generated/openapi/sdk.gen';
import type { TotpSetupDto, TotpStatusDto } from '$lib/api/generated/openapi/types.gen';

/** A refusal with the server's `error_type` (`TotpInvalid`, …). */
export class TotpError extends Error {
	constructor(
		message: string,
		readonly errorType: string | null
	) {
		super(message);
	}
}

/** The SDK throws the parsed error body; keep its `error_type`. */
function toTotpError(e: unknown): TotpError {
	const body = (e ?? {}) as { error_type?: unknown; message?: unknown };
	const errorType = typeof body.error_type === 'string' ? body.error_type : null;
	const message = typeof body.message === 'string' ? body.message : 'TOTP request failed';
	return new TotpError(message, errorType);
}

export async function totpStatus(): Promise<TotpStatusDto> {
	try {
		return await sdkGet({ throwOnError: true });
	} catch (e) {
		throw toTotpError(e);
	}
}

export async function beginTotp(): Promise<TotpSetupDto> {
	try {
		return await sdkSetup({ throwOnError: true });
	} catch (e) {
		throw toTotpError(e);
	}
}

/** Returns the backup codes, shown once. */
export async function confirmTotp(code: string): Promise<string[]> {
	try {
		return (await sdkConfirm({ body: { code }, throwOnError: true })).backup_codes;
	} catch (e) {
		throw toTotpError(e);
	}
}

export async function disableTotp(code: string): Promise<void> {
	try {
		await sdkDisable({ body: { code }, throwOnError: true });
	} catch (e) {
		throw toTotpError(e);
	}
}

/** Returns the new backup codes; the old ones stop working. */
export async function regenerateBackupCodes(code: string): Promise<string[]> {
	try {
		return (await sdkRegenerate({ body: { code }, throwOnError: true })).backup_codes;
	} catch (e) {
		throw toTotpError(e);
	}
}
