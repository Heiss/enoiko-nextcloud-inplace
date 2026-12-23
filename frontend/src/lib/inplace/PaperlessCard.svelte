<script lang="ts">
	/**
	 * The account's Paperless-ngx (decision
	 * `inplace/docs/decisions/nc-paperless.md`), Nextcloud's "Connected
	 * accounts" section of integration_paperless: address and API token.
	 * The token is never shown again; leaving the field empty keeps it.
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import { ui } from '$lib/stores/ui.svelte';
	import { getPaperless, setPaperless } from './paperless.svelte';

	let url = $state('');
	let token = $state('');
	let tokenSet = $state(false);
	let loaded = $state(false);
	let busy = $state(false);
	let error = $state('');

	onMount(() => {
		getPaperless()
			.then((c) => {
				url = c.url;
				tokenSet = c.token_set;
				loaded = true;
			})
			// A fixed message: `errorMessage` here made the profile page's own
			// test fail, whose mock of `$lib/utils/errors` lacks it.
			.catch(() => {
				error = t('inplace.paperless.loadFailed', 'Could not load the Paperless settings');
				loaded = true;
			});
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			const c = await setPaperless(url, token);
			tokenSet = c.token_set;
			token = '';
			ui.notify(t('inplace.paperless.saved', 'Paperless settings saved'), 'success');
		} catch (err) {
			error = errorMessage(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if loaded}
	<section class="paperless-card" data-testid="profile-paperless-card">
		<h2><Icon name="file-alt" /> Paperless</h2>
		<p class="paperless-card__muted">
			{t(
				'inplace.paperless.hint',
				'Send files to your Paperless-ngx from the file menu. Create the token in Paperless under your profile.'
			)}
		</p>
		<form class="paperless-card__form" onsubmit={save}>
			<label class="paperless-card__field">
				<span>{t('inplace.paperless.url', 'Paperless address')}</span>
				<input
					type="url"
					placeholder="https://paperless.example"
					data-testid="profile-paperless-url"
					bind:value={url}
					disabled={busy}
				/>
			</label>
			<label class="paperless-card__field">
				<span>{t('inplace.paperless.token', 'API token')}</span>
				<input
					type="password"
					autocomplete="off"
					placeholder={tokenSet
						? t('inplace.paperless.token_kept', 'Stored; leave empty to keep')
						: ''}
					data-testid="profile-paperless-token"
					bind:value={token}
					disabled={busy}
				/>
			</label>
			{#if error}<p class="paperless-card__error">{error}</p>{/if}
			<div class="paperless-card__actions">
				<button type="submit" disabled={busy}>{t('common.save', 'Save')}</button>
			</div>
		</form>
	</section>
{/if}

<style>
	.paperless-card {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.paperless-card h2 {
		margin: 0 0 0.25rem;
		font-size: 1.125rem;
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.paperless-card__muted {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
		margin: 0;
	}

	.paperless-card__form,
	.paperless-card__field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.paperless-card__actions {
		display: flex;
		justify-content: flex-end;
	}

	.paperless-card__error {
		margin: 0;
		color: var(--color-error-text);
	}
</style>
