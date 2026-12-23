<script lang="ts">
	/**
	 * Photos known by their ids only, in the given order, with the lightbox.
	 */
	import type { Snippet } from 'svelte';
	import PhotoLightbox from '$lib/components/PhotoLightbox.svelte';
	import { fileThumbnailUrl } from '$lib/api/endpoints/files';
	import { minimalPhotoItem } from '$lib/utils/media';

	interface Props {
		ids: string[];
		/** Of each photo: `<testid>-<file id>`. */
		testid: string;
		/** A photo was deleted in the lightbox. */
		ondelete: (id: string) => void;
		/** A button over the photo. */
		action?: Snippet<[string]>;
	}

	let { ids, testid, ondelete, action }: Props = $props();

	const items = $derived(ids.map(minimalPhotoItem));
	let lightbox = $state(-1);
</script>

<ul class="photo-grid">
	{#each ids as id, i (id)}
		<li class="photo-grid__cell">
			<button
				class="photo-grid__open"
				data-testid={`${testid}-${id}`}
				onclick={() => (lightbox = i)}
			>
				<img src={fileThumbnailUrl(id, 'preview')} alt="" loading="lazy" decoding="async" />
			</button>
			{#if action}
				<div class="photo-grid__action">{@render action(id)}</div>
			{/if}
		</li>
	{/each}
</ul>

<PhotoLightbox {items} bind:index={lightbox} onDelete={ondelete} />

<style>
	.photo-grid {
		list-style: none;
		margin: 0;
		padding: 0 1rem 1rem;
		display: grid;
		grid-template-columns: repeat(auto-fill, minmax(9rem, 1fr));
		gap: 0.25rem;
	}

	.photo-grid__cell {
		position: relative;
		aspect-ratio: 1;
		overflow: hidden;
		border-radius: var(--radius-sm);
		background: var(--color-bg-muted);
	}

	.photo-grid__open {
		display: block;
		width: 100%;
		height: 100%;
		border: none;
		padding: 0;
		cursor: pointer;
		background: none;
	}

	.photo-grid__open img {
		width: 100%;
		height: 100%;
		object-fit: cover;
		display: block;
	}

	.photo-grid__action {
		position: absolute;
		inset-block-end: var(--space-1);
		inset-inline-end: var(--space-1);
	}
</style>
