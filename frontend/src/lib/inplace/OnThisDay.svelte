<script lang="ts">
	/**
	 * Photos of this day in earlier years, one card a year, above the
	 * timeline. Nothing to see when there are none; and as nobody asked for
	 * them, a failure is not worth a message.
	 */
	import PhotoLightbox from '$lib/components/PhotoLightbox.svelte';
	import { fileThumbnailUrl } from '$lib/api/endpoints/files';
	import { t } from '$lib/i18n/index.svelte';
	import { minimalPhotoItem } from '$lib/utils/media';
	import { onThisDay, yearsAgo, type PhotosOfYear } from './photoLibrary';

	interface Props {
		/** A photo was deleted in the lightbox. */
		ondelete: (id: string) => void;
	}

	let { ondelete }: Props = $props();

	let years = $state<PhotosOfYear[]>([]);
	let open = $state<number | null>(null);
	let lightbox = $state(-1);
	const items = $derived(
		(years.find((y) => y.years_ago === open)?.file_ids ?? []).map(minimalPhotoItem)
	);

	onThisDay(new Date()).then(
		(all) => (years = all),
		() => {}
	);

	function show(year: PhotosOfYear) {
		open = year.years_ago;
		lightbox = 0;
	}

	function gone(id: string) {
		years = years
			.map((y) => ({ ...y, file_ids: y.file_ids.filter((x) => x !== id) }))
			.filter((y) => y.file_ids.length > 0);
		ondelete(id);
	}
</script>

{#if years.length > 0}
	<section class="this-day" aria-label={t('photos.on_this_day', 'On this day')}>
		<h2 class="this-day__title">{t('photos.on_this_day', 'On this day')}</h2>
		<ul class="this-day__years">
			{#each years as year (year.years_ago)}
				<li>
					<button
						class="this-day__year"
						data-testid={`on-this-day-${year.years_ago}`}
						onclick={() => show(year)}
					>
						<img
							src={fileThumbnailUrl(year.file_ids[0], 'preview')}
							alt=""
							loading="lazy"
							decoding="async"
						/>
						<span class="this-day__label">{yearsAgo(year.years_ago)}</span>
					</button>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<PhotoLightbox {items} bind:index={lightbox} onDelete={gone} />

<style>
	.this-day {
		padding: var(--space-3) 1rem 0;
	}

	.this-day__title {
		margin: 0 0 var(--space-2);
		color: var(--color-text-heading);
		font-size: 1rem;
	}

	.this-day__years {
		list-style: none;
		margin: 0;
		padding: 0 0 var(--space-2);
		display: flex;
		gap: var(--space-2);
		overflow-x: auto;
	}

	.this-day__year {
		display: block;
		width: 8rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		padding: 0;
		overflow: hidden;
		background: var(--color-bg-surface);
		color: var(--color-text);
		cursor: pointer;
	}

	.this-day__year img {
		display: block;
		width: 100%;
		height: 6rem;
		object-fit: cover;
		background: var(--color-bg-muted);
	}

	.this-day__label {
		display: block;
		padding: var(--space-1) var(--space-2);
		font-size: 0.85rem;
	}
</style>
