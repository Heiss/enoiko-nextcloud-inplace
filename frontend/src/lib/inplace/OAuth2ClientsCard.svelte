<script lang="ts">
	/**
	 * Admin card for Nextcloud OAuth2 clients — inplace layer, decision
	 * `inplace/docs/decisions/nc-oauth2.md`. Mirrors Nextcloud's
	 * Security > "OAuth 2.0 clients": register a client by name and
	 * redirect URI, see its secret once, delete it (which revokes its grants).
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import type { OAuth2ClientDto } from '$lib/api/generated/openapi/types.gen';
	import {
		clientFormReady,
		createOAuth2Client,
		deleteOAuth2Client,
		listOAuth2Clients
	} from './oauth2';

	/** The admin page's copy-with-toast, so the behaviour stays in one place. */
	let { copyText }: { copyText: (text: string) => void } = $props();

	let clients = $state<OAuth2ClientDto[] | null>(null);
	let name = $state('');
	let redirectUri = $state('');
	let created = $state<OAuth2ClientDto | null>(null);
	let busy = $state(false);
	let error = $state('');

	async function refresh() {
		try {
			clients = await listOAuth2Clients();
		} catch (e) {
			error = errorMessage(e);
		}
	}

	onMount(refresh);

	async function run(action: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await action();
			await refresh();
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	const add = (e: SubmitEvent) => {
		e.preventDefault();
		return run(async () => {
			created = await createOAuth2Client(name, redirectUri);
			name = '';
			redirectUri = '';
		});
	};

	const remove = (c: OAuth2ClientDto) => {
		const msg = t(
			'admin.oauth2_delete_confirm',
			{ name: c.name },
			'Delete "{{name}}"? Apps signed in with it lose access.'
		);
		if (!window.confirm(msg)) return;
		return run(async () => {
			await deleteOAuth2Client(c.id);
			if (created?.id === c.id) created = null;
		});
	};
</script>

<section class="oauth2-clients" data-testid="admin-oauth2-clients">
	<h2><Icon name="key" /> {t('admin.oauth2_title', 'OAuth 2.0 clients')}</h2>
	<p class="oauth2-clients__muted">
		{t(
			'admin.oauth2_hint',
			'Let other services sign in on behalf of your users, as on Nextcloud. Clients carried over from Nextcloud keep working.'
		)}
	</p>

	{#if created?.client_secret}
		<div class="oauth2-clients__secret" data-testid="admin-oauth2-created">
			<p class="oauth2-clients__muted">
				{t('admin.oauth2_secret_once', 'Copy the secret now. It is not shown again.')}
			</p>
			{#each [[t('admin.oauth2_client_id', 'Client ID'), created.client_id], [t('admin.oauth2_secret', 'Secret'), created.client_secret]] as [label, value] (label)}
				<p class="oauth2-clients__pair">
					<span>{label}</span>
					<code>{value}</code>
					<button
						type="button"
						class="btn btn-icon"
						title={t('common.copy', 'Copy')}
						aria-label={t('common.copy', 'Copy')}
						onclick={() => copyText(value)}
					>
						<Icon name="copy" />
					</button>
				</p>
			{/each}
		</div>
	{/if}

	{#if clients === null}
		<p class="oauth2-clients__muted">{t('common.loading', 'Loading…')}</p>
	{:else if clients.length === 0}
		<p class="oauth2-clients__muted">{t('admin.oauth2_none', 'No clients registered.')}</p>
	{:else}
		<ul class="oauth2-clients__list" data-testid="admin-oauth2-list">
			{#each clients as c (c.id)}
				<li class="oauth2-clients__item">
					<div class="oauth2-clients__facts">
						<strong>{c.name}</strong>
						<span class="oauth2-clients__muted">{c.redirect_uri}</span>
						<code class="oauth2-clients__id">{c.client_id}</code>
					</div>
					<button
						type="button"
						class="btn btn-icon"
						data-testid="admin-oauth2-delete-btn"
						title={t('common.delete', 'Delete')}
						aria-label={t('common.delete', 'Delete')}
						onclick={() => remove(c)}
						disabled={busy}
					>
						<Icon name="trash" />
					</button>
				</li>
			{/each}
		</ul>
	{/if}

	<form class="oauth2-clients__form" onsubmit={add}>
		<label>
			<span>{t('admin.oauth2_name', 'Name')}</span>
			<input type="text" data-testid="admin-oauth2-name" bind:value={name} disabled={busy} />
		</label>
		<label>
			<span>{t('admin.oauth2_redirect', 'Redirection URI')}</span>
			<input
				type="url"
				placeholder="https://"
				data-testid="admin-oauth2-redirect"
				bind:value={redirectUri}
				disabled={busy}
			/>
		</label>
		<button
			type="submit"
			class="btn btn-primary"
			data-testid="admin-oauth2-add-btn"
			disabled={busy || !clientFormReady(name, redirectUri)}
		>
			{t('admin.oauth2_add', 'Add')}
		</button>
	</form>

	{#if error}
		<p class="oauth2-clients__error" role="alert">{error}</p>
	{/if}
</section>

<style>
	.oauth2-clients {
		container-type: inline-size;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		margin-top: 1.5rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.oauth2-clients h2 {
		margin: 0;
		font-size: 1.125rem;
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.oauth2-clients__muted {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
		margin: 0;
	}

	.oauth2-clients__list {
		margin: 0;
		padding: 0;
		list-style: none;
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.oauth2-clients__item {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.75rem;
		padding: 0.5rem 0;
		border-bottom: 1px solid var(--color-border);
	}

	.oauth2-clients__facts {
		display: flex;
		flex-direction: column;
		min-width: 0;
		gap: 0.125rem;
	}

	.oauth2-clients__id,
	.oauth2-clients__pair code {
		word-break: break-all;
		font-size: var(--text-sm);
	}

	.oauth2-clients__pair {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin: 0;
	}

	.oauth2-clients__form {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
	}

	.oauth2-clients__form label {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		flex: 1;
	}

	@container (min-width: 48rem) {
		.oauth2-clients__form {
			flex-direction: row;
			align-items: flex-end;
		}
	}

	.oauth2-clients__error {
		margin: 0;
		color: var(--color-error-text);
	}
</style>
