<script lang="ts">
	/** Choose the folders whose photos the photo page shows. */
	import Button from '$lib/components/Button.svelte';
	import Modal from '$lib/components/Modal.svelte';
	import { listFolder } from '$lib/api/endpoints/folders';
	import type { FolderItem } from '$lib/api/types';
	import { useAsyncAction } from '$lib/composables/useAsyncAction.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { drives, driveIcon } from '$lib/stores/drives.svelte';
	import { choosePhotoFolders, photoFolders } from './photoLibrary';

	interface Props {
		open: boolean;
		/** The page has to load its photos anew. */
		onchanged: () => void;
	}

	let { open = $bindable(), onchanged }: Props = $props();

	type Place = Pick<FolderItem, 'id' | 'name'>;

	let chosen = $state<Place[]>([]);
	/** The way down to the folder on view; empty shows the drives. */
	let trail = $state<Place[]>([]);
	let inside = $state<Place[]>([]);
	const action = useAsyncAction();

	const here = $derived(trail.at(-1));
	const isChosen = $derived(chosen.some((f) => f.id === here?.id));

	$effect(() => {
		if (!open) return;
		trail = [];
		inside = [];
		void action.run(async () => {
			await drives.load();
			chosen = await photoFolders();
		});
	});

	function go(to: Place[]) {
		void action.run(async () => {
			const last = to.at(-1);
			inside = last ? (await listFolder(last.id)).folders : [];
			trail = to;
		});
	}

	function save(folders: Place[]) {
		void action.run(async () => {
			chosen = await choosePhotoFolders(folders.map((f) => f.id));
			onchanged();
		});
	}
</script>

<Modal bind:open title={t('photos.folders.title', 'Folders with photos')}>
	{#if action.error}
		<p class="form-error" role="alert">{action.error}</p>
	{/if}

	{#if chosen.length === 0}
		<p class="photo-folders__all">
			{t('photos.folders.all', 'This page shows the photos of all folders.')}
		</p>
	{:else}
		<ul class="photo-folders__list" data-testid="photo-folders-chosen">
			{#each chosen as folder (folder.id)}
				<li class="photo-folders__row">
					<Icon name="folder" />
					<span class="photo-folders__name">{folder.name}</span>
					<button
						class="photo-folders__remove"
						title={t('photos.folders.remove', 'Remove')}
						aria-label={`${t('photos.folders.remove', 'Remove')}: ${folder.name}`}
						disabled={action.busy}
						data-testid={`photo-folders-remove-${folder.id}`}
						onclick={() => save(chosen.filter((f) => f.id !== folder.id))}
					>
						<Icon name="times" />
					</button>
				</li>
			{/each}
		</ul>
	{/if}

	<div class="photo-folders__trail">
		{#if here}
			<button
				class="photo-folders__up"
				title={t('dialogs.go_to_parent', 'Go to parent')}
				aria-label={t('dialogs.go_to_parent', 'Go to parent')}
				disabled={action.busy}
				data-testid="photo-folders-up"
				onclick={() => go(trail.slice(0, -1))}
			>
				<Icon name="level-up-alt" />
			</button>
			<span class="photo-folders__name">{trail.map((f) => f.name).join(' / ')}</span>
			<Button
				variant="primary"
				disabled={action.busy || isChosen}
				data-testid="photo-folders-add"
				onclick={() => here && save([...chosen, here])}
			>
				{t('photos.folders.add', 'Add this folder')}
			</Button>
		{:else}
			{t('photos.folders.hint', 'Choose a folder to show only its photos.')}
		{/if}
	</div>
	<ul class="photo-folders__list">
		{#if here}
			{#each inside as folder (folder.id)}
				<li>
					<button
						class="photo-folders__row photo-folders__enter"
						disabled={action.busy}
						data-testid={`photo-folders-enter-${folder.id}`}
						onclick={() => go([...trail, folder])}
					>
						<Icon name="folder" />
						<span class="photo-folders__name">{folder.name}</span>
					</button>
				</li>
			{/each}
		{:else}
			{#each drives.drives as drive (drive.id)}
				<li>
					<button
						class="photo-folders__row photo-folders__enter"
						disabled={action.busy}
						data-testid={`photo-folders-enter-${drive.root_folder_id}`}
						onclick={() => go([{ id: drive.root_folder_id, name: drive.name }])}
					>
						<Icon name={driveIcon(drive)} />
						<span class="photo-folders__name">{drive.name}</span>
					</button>
				</li>
			{/each}
		{/if}
	</ul>
</Modal>

<style>
	.photo-folders__all {
		margin: 0 0 var(--space-2);
	}

	.photo-folders__list {
		list-style: none;
		margin: 0;
		padding: 0;
		max-height: 30vh;
		overflow-y: auto;
	}

	.photo-folders__row {
		display: flex;
		align-items: center;
		gap: var(--space-2);
		width: 100%;
		padding: var(--space-2) 0;
		color: var(--color-text);
	}

	.photo-folders__enter,
	.photo-folders__remove,
	.photo-folders__up {
		border: none;
		background: none;
		font: inherit;
		text-align: start;
		cursor: pointer;
	}

	.photo-folders__remove,
	.photo-folders__up {
		padding: var(--space-1) var(--space-2);
		color: var(--color-text-muted);
	}

	.photo-folders__name {
		flex: 1;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}

	.photo-folders__trail {
		display: flex;
		align-items: center;
		gap: var(--space-2);
		margin-top: var(--space-3);
		padding-top: var(--space-3);
		border-top: 1px solid var(--color-border);
	}
</style>
