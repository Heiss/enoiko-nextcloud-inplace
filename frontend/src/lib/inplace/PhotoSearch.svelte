<script lang="ts">
	/**
	 * Search in the photo catalogue (`GET /api/photos/search`): words match
	 * tags, people and file names, a sentence matches what is in the picture.
	 * Results come best first, so they are not grouped by date.
	 */
	import EmptyState from '$lib/components/EmptyState.svelte';
	import PhotoLightbox from '$lib/components/PhotoLightbox.svelte';
	import { fileThumbnailUrl } from '$lib/api/endpoints/files';
	import { searchPhotos } from '$lib/api/endpoints/photos';
	import type { FileItem } from '$lib/api/types';
	import { t } from '$lib/i18n/index.svelte';
	import { errorToast } from '$lib/utils/errors';
	import { minimalPhotoItem } from '$lib/utils/media';

	/** Typing pauses this long before the server is asked. */
	const PAUSE_MS = 350;

	let query = $state('');
	/** The query `photos` answers; null while none has been answered. */
	let answered = $state<string | null>(null);
	let photos = $state<FileItem[]>([]);
	let lightbox = $state(-1);

	$effect(() => {
		const wanted = query.trim();
		if (!wanted) {
			photos = [];
			answered = null;
			return;
		}
		const request = new AbortController();
		const timer = setTimeout(async () => {
			try {
				const ids = await searchPhotos(wanted, request.signal);
				if (request.signal.aborted) return;
				lightbox = -1;
				photos = ids.map(minimalPhotoItem);
				answered = wanted;
			} catch (e) {
				if (!request.signal.aborted) errorToast(e);
			}
		}, PAUSE_MS);
		return () => {
			clearTimeout(timer);
			request.abort();
		};
	});

	function onDeletePhoto(id: string) {
		photos = photos.filter((p) => p.id !== id);
	}
</script>

<div class="photo-search">
	<!-- svelte-ignore a11y_autofocus -->
	<input
		class="photo-search__input"
		type="search"
		autofocus
		data-testid="photo-search-input"
		aria-label={t('photos.tab_search', 'Search')}
		placeholder={t('photos.search_placeholder', 'Beach, a name, a description…')}
		bind:value={query}
	/>
</div>

{#if answered !== null && photos.length === 0}
	<EmptyState icon="search" title={t('photos.search_empty', 'No matching photos')} />
{:else}
	<ul class="photo-search__results">
		{#each photos as photo, i (photo.id)}
			<li class="photo-search__cell">
				<button
					class="photo-search__open"
					data-testid={`photo-search-hit-${photo.id}`}
					onclick={() => (lightbox = i)}
				>
					<img src={fileThumbnailUrl(photo.id, 'preview')} alt="" loading="lazy" decoding="async" />
				</button>
			</li>
		{/each}
	</ul>
{/if}

<PhotoLightbox items={photos} bind:index={lightbox} onDelete={onDeletePhoto} />

<style>
	.photo-search {
		padding: 1rem;
	}

	.photo-search__input {
		width: 100%;
		max-width: 40rem;
		padding: var(--space-2) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-surface);
		color: var(--color-text);
		font-size: 1rem;
	}

	.photo-search__results {
		list-style: none;
		margin: 0;
		padding: 0 1rem 1rem;
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(9rem, 1fr));
		gap: 0.25rem;
	}

	.photo-search__cell {
		position: relative;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: var(--radius-sm);
		background: var(--color-bg-muted);
	}

	.photo-search__open {
		display: block;
		width: 100%;
		height: 100%;
		border: none;
		padding: 0;
		cursor: pointer;
		background: none;
	}

	.photo-search__open img {
		width: 100%;
		height: 100%;
		object-fit: cover;
		display: block;
	}
</style>
