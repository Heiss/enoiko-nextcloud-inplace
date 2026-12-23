<script lang="ts">
	/** The photos one has put away, and the way back for them. */
	import Button from '$lib/components/Button.svelte';
	import EmptyState from '$lib/components/EmptyState.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorToast } from '$lib/utils/errors';
	import PhotoGrid from './PhotoGrid.svelte';
	import { ARCHIVE_PAGE, archive, archived } from './photoLibrary';

	interface Props {
		/** Photos are back on the page. */
		onrestored: () => void;
	}

	let { onrestored }: Props = $props();

	/** null until the server has answered. */
	let ids = $state<string[] | null>(null);
	let more = $state(false);
	let busy = $state(false);

	async function load() {
		busy = true;
		try {
			const page = await archived(ids?.length ?? 0);
			ids = [...(ids ?? []), ...page.filter((id) => !ids?.includes(id))];
			more = page.length === ARCHIVE_PAGE;
		} catch (e) {
			errorToast(e);
		} finally {
			busy = false;
		}
	}
	void load();

	const without = (id: string) => (ids ?? []).filter((x) => x !== id);

	async function takeBack(id: string) {
		try {
			await archive([id], false);
			ids = without(id);
			onrestored();
		} catch (e) {
			errorToast(e);
		}
	}
</script>

{#if ids?.length === 0}
	<EmptyState
		icon="file-archive"
		title={t('photos.archive.empty', 'Nothing archived')}
		hint={t(
			'photos.archive.hint',
			'Archived photos stay in your files, but not on this page. Select photos under Moments to archive them.'
		)}
	/>
{:else if ids}
	<div class="photo-archive">
		<PhotoGrid {ids} testid="photo-archived" ondelete={(id) => (ids = without(id))}>
			{#snippet action(id)}
				<button
					class="photo-archive__back"
					title={t('photos.archive.restore', 'Show again')}
					aria-label={t('photos.archive.restore', 'Show again')}
					data-testid={`photo-restore-${id}`}
					onclick={() => takeBack(id)}
				>
					<Icon name="undo" />
				</button>
			{/snippet}
		</PhotoGrid>
		{#if more}
			<Button disabled={busy} data-testid="photo-archive-more" onclick={load}>
				{t('photos.archive.more', 'Show more')}
			</Button>
		{/if}
	</div>
{/if}

<style>
	.photo-archive {
		padding-top: 1rem;
		text-align: center;
	}

	.photo-archive__back {
		width: 2rem;
		height: 2rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-surface);
		color: var(--color-text);
		cursor: pointer;
	}
</style>
