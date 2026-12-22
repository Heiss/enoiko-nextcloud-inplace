<script lang="ts">
	/**
	 * "<client> wants to access your account" — the consent step of a
	 * Nextcloud OAuth2 client (inplace layer, decision `nc-oauth2.md`).
	 * The page is behind sign-in, so the user has already logged in (with
	 * TOTP when enrolled). The client appears in the app password list
	 * afterwards and can be revoked there.
	 */
	import { onMount } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { grantOauth2, oauth2ClientName, validClientId } from './oauth2';

	const clientId = $derived(page.url.searchParams.get('client_id') ?? '');
	const oauthState = $derived(page.url.searchParams.get('state') ?? '');

	let name = $state<string | null>(null);
	let busy = $state(false);
	let error = $state('');

	onMount(async () => {
		if (!validClientId(clientId)) {
			error = t('oauth2.unknown_client', 'This application is not registered here.');
			return;
		}
		try {
			name = await oauth2ClientName(clientId);
		} catch {
			error = t('oauth2.unknown_client', 'This application is not registered here.');
		}
	});

	async function allow() {
		busy = true;
		error = '';
		try {
			// The client's own address, registered by an admin: leave the SPA.
			window.location.assign(await grantOauth2(clientId, oauthState));
		} catch (e) {
			error = e instanceof Error ? e.message : t('oauth2.failed', 'Access could not be granted.');
			busy = false;
		}
	}

	const cancel = () => goto(resolve('/'));
</script>

<section class="oauth2-consent" data-testid="oauth2-consent">
	<h1><Icon name="shield-alt" /> {t('oauth2.title', 'Connect an application')}</h1>
	{#if name}
		<p>
			{t(
				'oauth2.question',
				{ name },
				'{{name}} wants to access your files, calendars and contacts.'
			)}
		</p>
		<p class="oauth2-consent__muted">
			{t(
				'oauth2.revoke_hint',
				'It gets an app password, which you can revoke at any time in your security settings.'
			)}
		</p>
		<div class="oauth2-consent__actions">
			<button type="button" onclick={cancel} disabled={busy}>
				{t('common.cancel', 'Cancel')}
			</button>
			<button
				type="button"
				class="primary"
				data-testid="oauth2-allow-btn"
				onclick={allow}
				disabled={busy}
			>
				{t('oauth2.allow', 'Grant access')}
			</button>
		</div>
	{/if}
	{#if error}
		<p class="oauth2-consent__error" role="alert">{error}</p>
	{/if}
</section>

<style>
	.oauth2-consent {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		max-width: 32rem;
		margin: 2rem auto;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.oauth2-consent h1 {
		margin: 0;
		font-size: 1.25rem;
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.oauth2-consent p {
		margin: 0;
	}

	.oauth2-consent__muted {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
	}

	.oauth2-consent__actions {
		display: flex;
		gap: 0.5rem;
		justify-content: flex-end;
	}

	.oauth2-consent__error {
		color: var(--color-error-text);
	}
</style>
