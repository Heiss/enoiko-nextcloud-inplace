<script lang="ts">
	/** Put the selected photos into an album, an existing one or a new one. */
	import Button from '$lib/components/Button.svelte';
	import Modal from '$lib/components/Modal.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { ui } from '$lib/stores/ui.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import { addToAlbum, createAlbum, listAlbums, type Album } from './albums';

	interface Props {
		open: boolean;
		fileIds: string[];
		/** The photos are in the album. */
		onadded: () => void;
	}

	let { open = $bindable(), fileIds, onadded }: Props = $props();

	let albums = $state<Album[]>([]);
	let name = $state('');
	let busy = $state(false);
	let error = $state('');

	$effect(() => {
		if (!open) return;
		name = '';
		error = '';
		listAlbums().then(
			(all) => (albums = all),
			(e) => (error = errorMessage(e))
		);
	});

	async function put(into: () => Promise<Album>) {
		busy = true;
		error = '';
		try {
			const album = await into();
			const { added, refused } = await addToAlbum(album.id, fileIds);
			ui.notify(
				t('photos.album.added', { n: added, name: album.name }, '{{n}} added to {{name}}.'),
				'success'
			);
			if (refused) {
				ui.notify(
					t(
						'photos.album.refused',
						{ n: refused },
						'{{n}} not added: you may not share these photos.'
					),
					'warning'
				);
			}
			open = false;
			onadded();
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function create(e: SubmitEvent) {
		e.preventDefault();
		if (name.trim()) void put(() => createAlbum(name));
	}
</script>

<Modal bind:open title={t('photos.album.add', 'Add to album')}>
	{#if error}
		<p class="to-album__error" role="alert">{error}</p>
	{/if}
	<ul class="to-album__list">
		{#each albums as album (album.id)}
			<li>
				<button
					class="to-album__album"
					disabled={busy}
					data-testid="to-album-existing"
					onclick={() => put(async () => album)}
				>
					<Icon name="images" />
					<span class="to-album__name">
						{album.own ? album.name : `${album.name} (${album.owner_name})`}
					</span>
				</button>
			</li>
		{/each}
	</ul>
	<form class="to-album__new" onsubmit={create}>
		<input
			class="to-album__input"
			aria-label={t('photos.album.new', 'New album')}
			placeholder={t('photos.album.new', 'New album')}
			data-testid="to-album-name"
			bind:value={name}
		/>
		<Button
			type="submit"
			variant="primary"
			disabled={busy || !name.trim()}
			data-testid="to-album-create"
		>
			{t('common.create', 'Create')}
		</Button>
	</form>
</Modal>

<style>
	.to-album__error {
		margin: 0 0 var(--space-2);
		color: var(--color-danger);
	}

	.to-album__list {
		list-style: none;
		margin: 0 0 var(--space-3);
		padding: 0;
		max-height: 40vh;
		overflow-y: auto;
	}

	.to-album__album {
		display: flex;
		align-items: center;
		gap: var(--space-2);
		width: 100%;
		border: none;
		padding: var(--space-2) 0;
		background: none;
		color: var(--color-text);
		text-align: start;
		cursor: pointer;
	}

	.to-album__name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.to-album__new {
		display: flex;
		gap: var(--space-2);
	}

	.to-album__input {
		flex: 1;
		min-width: 0;
		padding: var(--space-2) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-surface);
		color: var(--color-text);
	}
</style>
