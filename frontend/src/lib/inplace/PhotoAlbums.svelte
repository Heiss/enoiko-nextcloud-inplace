<script lang="ts">
	/**
	 * Photo albums: one's own and those of other people one was let into.
	 * Photos come by way of the album (`albumPhotoUrl`), because the files of
	 * other people are closed to the viewer anywhere else.
	 */
	import Button from '$lib/components/Button.svelte';
	import EmptyState from '$lib/components/EmptyState.svelte';
	import PhotoLightbox from '$lib/components/PhotoLightbox.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { confirmDialog, formDialog, promptDialog } from '$lib/stores/dialogs.svelte';
	import { errorToast } from '$lib/utils/errors';
	import { isVideo } from '$lib/utils/media';
	import AlbumShareDialog from './AlbumShareDialog.svelte';
	import {
		albumPhotos,
		albumPhotoUrl,
		createAlbum,
		deleteAlbum,
		lightboxItem,
		listAlbums,
		removeFromAlbum,
		updateAlbum,
		type Album,
		type AlbumPhoto
	} from './albums';

	/** null until the server has answered. */
	let albums = $state<Album[] | null>(null);
	let open = $state<Album | null>(null);
	let photos = $state<AlbumPhoto[] | null>(null);
	let lightbox = $state(-1);
	let sharing = $state(false);

	const items = $derived((photos ?? []).map(lightboxItem));

	async function load() {
		try {
			albums = await listAlbums();
		} catch (e) {
			errorToast(e);
		}
	}
	void load();

	async function show(album: Album) {
		open = album;
		photos = null;
		lightbox = -1;
		try {
			const answer = await albumPhotos(album.id);
			if (open?.id === album.id) photos = answer;
		} catch (e) {
			if (open?.id !== album.id) return;
			errorToast(e);
			back();
		}
	}

	function back() {
		open = null;
		photos = null;
		void load();
	}

	async function create() {
		let created: Album | undefined;
		await promptDialog({
			title: t('photos.album.new', 'New album'),
			placeholder: t('photos.album.name', 'Album name'),
			confirmText: t('common.create', 'Create'),
			action: async (name) => {
				created = await createAlbum(name);
			}
		});
		if (created) await show(created);
	}

	async function edit(album: Album) {
		await formDialog({
			title: album.name,
			fields: [
				{ key: 'name', label: t('photos.album.name', 'Album name'), value: album.name },
				{ key: 'location', label: t('photos.album.location', 'Location'), value: album.location }
			],
			confirmText: t('common.save', 'Save'),
			action: async (values) => {
				open = await updateAlbum(album.id, { name: values.name, location: values.location });
			}
		});
	}

	async function remove(album: Album) {
		const text = album.own ? t('common.delete', 'Delete') : t('photos.album.leave', 'Leave album');
		const gone = await confirmDialog({
			title: `${text}: ${album.name}`,
			message: album.own
				? t('photos.album.delete_hint', 'The photos stay in your files.')
				: t('photos.album.leave_hint', 'Photos you added leave the album with you.'),
			confirmText: text,
			danger: true,
			action: () => deleteAlbum(album.id)
		});
		if (gone) back();
	}

	async function takeOut(album: Album, photo: AlbumPhoto) {
		try {
			await removeFromAlbum(album.id, photo.file_id);
			photos = (photos ?? []).filter((p) => p.file_id !== photo.file_id);
		} catch (e) {
			errorToast(e);
		}
	}

	function count(n: number): string {
		return t('photos.album.count', { n }, '{{n}} photos');
	}
</script>

{#if open}
	{@const album = open}
	<header class="album-head">
		<button
			class="album-head__back"
			title={t('people.back', 'Back')}
			aria-label={t('people.back', 'Back')}
			data-testid="album-back-btn"
			onclick={back}
		>
			<Icon name="arrow-left" />
		</button>
		<div class="album-head__text">
			<h2 class="album-head__name" data-testid="album-name">{album.name}</h2>
			<p class="album-head__facts">
				{[album.own ? '' : album.owner_name, album.location, photos ? count(photos.length) : '']
					.filter(Boolean)
					.join(' · ')}
			</p>
		</div>
		<div class="album-head__actions">
			{#if album.own}
				<Button icon="share-alt" data-testid="album-share-btn" onclick={() => (sharing = true)}>
					{t('actions.share', 'Share')}
				</Button>
				<Button icon="pen" data-testid="album-edit-btn" onclick={() => edit(album)}>
					{t('files.edit', 'Edit')}
				</Button>
			{/if}
			<Button variant="danger" data-testid="album-delete-btn" onclick={() => remove(album)}>
				{album.own ? t('common.delete', 'Delete') : t('photos.album.leave', 'Leave album')}
			</Button>
		</div>
	</header>

	{#if photos && photos.length === 0}
		<EmptyState
			icon="images"
			title={t('photos.empty_state', 'No photos yet')}
			hint={t('photos.album.empty_hint', 'Select photos under Moments to add them to an album.')}
		/>
	{:else if photos}
		<ul class="album-photos">
			{#each photos as photo, i (photo.file_id)}
				<li class="album-photos__cell">
					<button
						class="album-photos__open"
						aria-label={photo.name}
						data-testid={`album-photo-${photo.file_id}`}
						onclick={() => (lightbox = i)}
					>
						{#if isVideo(items[i])}
							<Icon name="video" />
						{:else}
							<img
								src={albumPhotoUrl(album.id, photo.file_id, 'preview')}
								alt=""
								loading="lazy"
								decoding="async"
							/>
						{/if}
					</button>
					<button
						class="album-photos__remove"
						title={t('photos.album.remove', 'Remove from album')}
						aria-label={t('photos.album.remove', 'Remove from album')}
						data-testid={`album-remove-${photo.file_id}`}
						onclick={() => takeOut(album, photo)}
					>
						<Icon name="times" />
					</button>
				</li>
			{/each}
		</ul>
		<PhotoLightbox
			{items}
			bind:index={lightbox}
			readOnly
			urlOf={(id, size) => albumPhotoUrl(album.id, id, size)}
		/>
	{/if}

	<AlbumShareDialog bind:open={sharing} {album} onshared={(a) => (open = a)} />
{:else if albums}
	<div class="albums-bar">
		<Button variant="primary" icon="plus" data-testid="album-new-btn" onclick={create}>
			{t('photos.album.new', 'New album')}
		</Button>
	</div>
	{#if albums.length === 0}
		<EmptyState
			icon="images"
			title={t('photos.album.empty', 'No albums yet')}
			hint={t('photos.album.empty_hint', 'Select photos under Moments to add them to an album.')}
		/>
	{:else}
		<ul class="albums">
			{#each albums as album (album.id)}
				<li>
					<button class="album-card" data-testid="album-card" onclick={() => show(album)}>
						<span class="album-card__cover">
							{#if album.cover}
								<img
									src={albumPhotoUrl(album.id, album.cover, 'preview')}
									alt=""
									loading="lazy"
									decoding="async"
								/>
							{:else}
								<Icon name="images" />
							{/if}
						</span>
						<span class="album-card__name">{album.name}</span>
						<span class="album-card__facts">
							{#if album.collaborators.length}<Icon name="share-alt" />{/if}
							{album.own ? '' : `${album.owner_name} · `}{count(album.photo_count)}
						</span>
					</button>
				</li>
			{/each}
		</ul>
	{/if}
{/if}

<style>
	.albums-bar {
		padding: 1rem 1rem 0;
	}

	.albums,
	.album-photos {
		list-style: none;
		margin: 0;
		padding: 1rem;
		display: grid;
	}

	.albums {
		grid-template-columns: repeat(auto-fill, minmax(10rem, 1fr));
		gap: 1rem;
	}

	.album-photos {
		grid-template-columns: repeat(auto-fill, minmax(9rem, 1fr));
		gap: 0.25rem;
	}

	.album-card {
		display: grid;
		gap: var(--space-1);
		width: 100%;
		border: none;
		padding: 0;
		background: none;
		color: var(--color-text);
		text-align: start;
		cursor: pointer;
	}

	.album-card__cover {
		display: grid;
		place-items: center;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: var(--radius-md);
		background: var(--color-bg-muted);
		color: var(--color-text-muted);
		font-size: 2rem;
	}

	.album-card__cover img,
	.album-photos__open img {
		width: 100%;
		height: 100%;
		object-fit: cover;
		display: block;
	}

	.album-card__name {
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-weight: var(--weight-medium);
	}

	.album-card__facts,
	.album-head__facts {
		margin: 0;
		color: var(--color-text-muted);
		font-size: var(--text-sm);
	}

	.album-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2) var(--space-3);
		padding: 1rem 1rem 0;
	}

	.album-head__back {
		border: none;
		padding: var(--space-2);
		background: none;
		color: var(--color-text);
		cursor: pointer;
	}

	.album-head__text {
		flex: 1 1 10rem;
		min-width: 0;
	}

	.album-head__name {
		margin: 0;
		overflow-wrap: anywhere;
		font-size: 1.25rem;
	}

	.album-head__actions {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
	}

	.album-photos__cell {
		position: relative;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: var(--radius-sm);
		background: var(--color-bg-muted);
	}

	.album-photos__open {
		display: grid;
		place-items: center;
		width: 100%;
		height: 100%;
		border: none;
		padding: 0;
		background: none;
		color: var(--color-text-muted);
		font-size: 2rem;
		cursor: pointer;
	}

	.album-photos__remove {
		position: absolute;
		top: 0.25rem;
		inset-inline-end: 0.25rem;
		display: grid;
		place-items: center;
		width: 2rem;
		height: 2rem;
		border: none;
		border-radius: 50%;
		background: var(--color-lightbox-btn-bg);
		color: var(--color-lightbox-btn-text);
		cursor: pointer;
	}

	/* A pointer finds it on the photo; a finger has nothing to hover with. */
	@media (hover: hover) {
		.album-photos__remove {
			opacity: 0;
		}

		.album-photos__cell:hover .album-photos__remove,
		.album-photos__remove:focus-visible {
			opacity: 1;
		}
	}
</style>
