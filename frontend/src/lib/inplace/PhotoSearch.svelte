<script lang="ts">
	/**
	 * Search in the photo catalogue (`GET /api/photos/search`): words match
	 * tags, people and file names, a sentence matches what is in the picture.
	 * Results come best first, so they are not grouped by date.
	 */
	import EmptyState from '$lib/components/EmptyState.svelte';
	import { searchPhotos } from '$lib/api/endpoints/photos';
	import { t } from '$lib/i18n/index.svelte';
	import { errorToast } from '$lib/utils/errors';
	import PhotoGrid from './PhotoGrid.svelte';

	/** Typing pauses this long before the server is asked. */
	const PAUSE_MS = 350;

	let query = $state('');
	/** The query `photos` answers; null while none has been answered. */
	let answered = $state<string | null>(null);
	let photos = $state<string[]>([]);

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
				photos = ids;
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
	<PhotoGrid
		ids={photos}
		testid="photo-search-hit"
		ondelete={(id) => (photos = photos.filter((p) => p !== id))}
	/>
{/if}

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
</style>
