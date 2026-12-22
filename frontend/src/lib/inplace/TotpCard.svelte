<script lang="ts">
	/**
	 * Two-factor authentication (TOTP) card for the account page — inplace
	 * layer, decision `inplace/docs/decisions/nc-totp.md`. Enrol with an
	 * authenticator app, see the backup codes once, turn it off with a code.
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import type { TotpSetupDto, TotpStatusDto } from '$lib/api/generated/openapi/types.gen';
	import {
		TotpError,
		beginTotp,
		confirmTotp,
		disableTotp,
		regenerateBackupCodes,
		totpStatus
	} from './totp';

	let status = $state<TotpStatusDto | null>(null);
	let setup = $state<TotpSetupDto | null>(null);
	let backupCodes = $state<string[]>([]);
	let code = $state('');
	let busy = $state(false);
	let error = $state('');

	async function refresh() {
		try {
			status = await totpStatus();
		} catch {
			status = null;
		}
	}

	onMount(refresh);

	function explain(e: unknown) {
		if (e instanceof TotpError && e.errorType === 'TotpInvalid') {
			return t('profile.totp_invalid', 'That code did not work. Enter the current code.');
		}
		return e instanceof Error ? e.message : String(e);
	}

	async function run(action: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await action();
		} catch (e) {
			error = explain(e);
		} finally {
			code = '';
			busy = false;
		}
	}

	const start = () =>
		run(async () => {
			backupCodes = [];
			setup = await beginTotp();
		});

	const confirm = (e: SubmitEvent) => {
		e.preventDefault();
		return run(async () => {
			backupCodes = await confirmTotp(code);
			setup = null;
			await refresh();
		});
	};

	const disable = () =>
		run(async () => {
			await disableTotp(code);
			backupCodes = [];
			await refresh();
		});

	const regenerate = () =>
		run(async () => {
			backupCodes = await regenerateBackupCodes(code);
			await refresh();
		});
</script>

{#if status}
	<section class="totp-card" data-testid="profile-totp-card">
		<h2><Icon name="shield-alt" /> {t('profile.totp_title', 'Two-factor authentication')}</h2>

		{#if backupCodes.length > 0}
			<p class="totp-card__muted">
				{t(
					'profile.totp_backup_codes_hint',
					'Backup codes. Each works once if you lose your device. They are shown only now.'
				)}
			</p>
			<ul class="totp-card__codes" data-testid="profile-totp-backup-codes">
				{#each backupCodes as c (c)}
					<li><code>{c}</code></li>
				{/each}
			</ul>
		{/if}

		{#if status.enabled}
			<p class="totp-card__muted">
				{t('profile.totp_enabled', 'A code from your authenticator app is asked at sign-in.')}
				{t('profile.totp_backup_left', { n: status.backup_codes_left }, '{{n}} backup codes left.')}
			</p>
			<label class="totp-card__field">
				<span>{t('profile.totp_current_code', 'Current code or backup code')}</span>
				<input
					type="text"
					inputmode="numeric"
					autocomplete="one-time-code"
					data-testid="profile-totp-code-input"
					bind:value={code}
					disabled={busy}
				/>
			</label>
			<div class="totp-card__actions">
				<button type="button" onclick={regenerate} disabled={busy || !code}>
					{t('profile.totp_new_backup_codes', 'New backup codes')}
				</button>
				<button
					type="button"
					data-testid="profile-totp-disable-btn"
					onclick={disable}
					disabled={busy || !code}
				>
					{t('profile.totp_disable', 'Turn off')}
				</button>
			</div>
		{:else if setup}
			<p class="totp-card__muted">
				{t(
					'profile.totp_setup_hint',
					'Add this key to your authenticator app, or open the link on the device that has the app, then enter the code it shows.'
				)}
			</p>
			<code class="totp-card__secret" data-testid="profile-totp-secret">{setup.secret}</code>
			<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- otpauth: is an app link, not a route -->
			<a href={setup.otpauth_uri}>{t('profile.totp_open_app', 'Open in authenticator app')}</a>
			<form class="totp-card__field" onsubmit={confirm}>
				<label>
					<span>{t('profile.totp_code', 'Code')}</span>
					<input
						type="text"
						inputmode="numeric"
						autocomplete="one-time-code"
						data-testid="profile-totp-confirm-input"
						bind:value={code}
						disabled={busy}
						required
					/>
				</label>
				<div class="totp-card__actions">
					<button type="submit" data-testid="profile-totp-confirm-btn" disabled={busy || !code}>
						{t('profile.totp_confirm', 'Turn on')}
					</button>
				</div>
			</form>
		{:else}
			<p class="totp-card__muted">
				{t(
					'profile.totp_off',
					'Protect your sign-in with a code from an authenticator app. App passwords of sync clients keep working.'
				)}
			</p>
			<div class="totp-card__actions">
				<button type="button" data-testid="profile-totp-setup-btn" onclick={start} disabled={busy}>
					{t('profile.totp_setup', 'Set up')}
				</button>
			</div>
		{/if}

		{#if error}
			<p class="totp-card__error" role="alert">{error}</p>
		{/if}
	</section>
{/if}

<style>
	.totp-card {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.totp-card h2 {
		margin: 0 0 0.25rem;
		font-size: 1.125rem;
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.totp-card__muted {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
		margin: 0;
	}

	.totp-card__field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.totp-card__secret {
		word-break: break-all;
		font-size: 1rem;
	}

	.totp-card__codes {
		display: grid;
		grid-template-columns: repeat(2, minmax(0, 1fr));
		gap: 0.25rem 1rem;
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.totp-card__actions {
		display: flex;
		gap: 0.5rem;
		justify-content: flex-end;
	}

	.totp-card__error {
		margin: 0;
		color: var(--color-error-text);
	}
</style>
