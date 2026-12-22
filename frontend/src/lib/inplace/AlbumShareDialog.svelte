<script lang="ts">
	/**
	 * Whom an album is shared with: accounts, groups, and anyone who has its
	 * public link. Each change counts at once.
	 */
	import Button from '$lib/components/Button.svelte';
	import Modal from '$lib/components/Modal.svelte';
	import { searchRecipients, type Recipient } from '$lib/api/endpoints/recipients';
	import { copyShareLink } from '$lib/api/endpoints/shares';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { serverConfig } from '$lib/stores/serverConfig.svelte';
	import { ui } from '$lib/stores/ui.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import { publicAlbumUrl, shareAlbum, type Album, type AlbumCollaborator } from './albums';

	interface Props {
		open: boolean;
		album: Album;
		onshared: (album: Album) => void;
	}

	let { open = $bindable(), album, onshared }: Props = $props();

	/** Typing pauses this long before the server is asked. */
	const PAUSE_MS = 250;

	let query = $state('');
	let found = $state<Recipient[]>([]);
	let busy = $state(false);
	let error = $state('');

	const people = $derived(album.collaborators.filter((c) => c.kind !== 'link'));
	const link = $derived(album.collaborators.find((c) => c.kind === 'link'));

	$effect(() => {
		const wanted = query.trim();
		if (!open || !wanted) {
			found = [];
			return;
		}
		let stale = false;
		const timer = setTimeout(async () => {
			try {
				const all = await searchRecipients(wanted);
				// An album has no invitations by e-mail.
				if (!stale) found = all.filter((r) => r.type !== 'email' && !isIn(r));
			} catch (e) {
				if (!stale) error = errorMessage(e);
			}
		}, PAUSE_MS);
		return () => {
			stale = true;
			clearTimeout(timer);
		};
	});

	function isIn(r: Recipient): boolean {
		return album.collaborators.some((c) => c.kind === r.type && c.id === r.id);
	}

	async function share(collaborators: Pick<AlbumCollaborator, 'kind' | 'id'>[]) {
		busy = true;
		error = '';
		try {
			onshared(await shareAlbum(album.id, collaborators));
			query = '';
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function add(r: Recipient) {
		if (r.type === 'email') return;
		void share([...album.collaborators, { kind: r.type, id: r.id }]);
	}

	function drop(gone: AlbumCollaborator) {
		void share(album.collaborators.filter((c) => c !== gone));
	}

	async function copy(token: string) {
		if (await copyShareLink(publicAlbumUrl(token))) {
			ui.notify(t('share.copied', 'Link copied'), 'success');
		} else {
			error = t('share.copy_failed', 'Could not copy link');
		}
	}
</script>

<Modal bind:open title={t('share.dialog_title', { name: album.name }, 'Share “{{name}}”')}>
	{#if error}
		<p class="album-share__error" role="alert">{error}</p>
	{/if}

	<h3 class="album-share__title">{t('share.people', 'People')}</h3>
	<input
		class="album-share__search"
		type="search"
		aria-label={t('share.searchPlaceholder', 'Search people…')}
		placeholder={t('share.searchPlaceholder', 'Search people…')}
		data-testid="album-share-search"
		bind:value={query}
	/>
	{#if found.length}
		<ul class="album-share__list">
			{#each found as r (r.type + r.id)}
				<li>
					<button
						class="album-share__hit"
						disabled={busy}
						data-testid="album-share-hit"
						onclick={() => add(r)}
					>
						<Icon name={r.type === 'group' ? 'users' : 'user'} />
						<span class="album-share__label">{r.label}</span>
						<Icon name="plus" />
					</button>
				</li>
			{/each}
		</ul>
	{/if}
	<ul class="album-share__list">
		{#each people as c (c.kind + c.id)}
			<li class="album-share__row" data-testid="album-share-person">
				<Icon name={c.kind === 'group' ? 'users' : 'user'} />
				<span class="album-share__label">{c.label}</span>
				<Button small disabled={busy} data-testid="album-share-drop" onclick={() => drop(c)}>
					{t('common.remove', 'Remove')}
				</Button>
			</li>
		{:else}
			<li class="album-share__none">{t('share.no_people', 'Not shared with anyone yet.')}</li>
		{/each}
	</ul>

	{#if serverConfig.features.sharing || link}
		<h3 class="album-share__title">{t('share.public_link', 'Public link')}</h3>
		<div class="album-share__row">
			{#if link}
				{@const token = link.id}
				<input
					class="album-share__search"
					readonly
					aria-label={t('share.public_link', 'Public link')}
					value={new URL(publicAlbumUrl(token), location.origin).href}
					data-testid="album-link"
				/>
				<Button small icon="copy" onclick={() => copy(token)}>{t('share.copy', 'Copy')}</Button>
				<Button small disabled={busy} data-testid="album-link-drop" onclick={() => drop(link)}>
					{t('common.remove', 'Remove')}
				</Button>
			{:else}
				<Button
					icon="link"
					disabled={busy}
					data-testid="album-link-create"
					onclick={() => share([...album.collaborators, { kind: 'link', id: '' }])}
				>
					{t('share.create_link', 'Create link')}
				</Button>
			{/if}
		</div>
	{/if}
</Modal>

<style>
	.album-share__title {
		margin: var(--space-3) 0 var(--space-2);
		font-size: 1rem;
	}

	.album-share__error {
		margin: 0;
		color: var(--color-danger);
	}

	.album-share__search {
		width: 100%;
		min-width: 0;
		padding: var(--space-2) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-surface);
		color: var(--color-text);
	}

	.album-share__list {
		list-style: none;
		margin: var(--space-2) 0 0;
		padding: 0;
	}

	.album-share__row,
	.album-share__hit {
		display: flex;
		align-items: center;
		gap: var(--space-2);
		width: 100%;
		padding: var(--space-1) 0;
	}

	.album-share__hit {
		border: none;
		background: none;
		color: var(--color-text);
		text-align: start;
		cursor: pointer;
	}

	.album-share__label {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.album-share__none {
		color: var(--color-text-muted);
	}
</style>
