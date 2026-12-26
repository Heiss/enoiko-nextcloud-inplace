<script lang="ts">
	/**
	 * What the visitors of a link may do: look, also upload and change, or
	 * only upload, with or without saying who they are (inplace layer, decision
	 * `inplace/docs/decisions/nc-resharing-and-link-uploads.md`).
	 */
	import { t } from '$lib/i18n/index.svelte';
	import type { ShareItem } from '$lib/api/types';
	import { errorToast } from '$lib/utils/errors';
	import { accessOf, choices, setAccess, type LinkAccess } from './linkUploads';

	let { share }: { share: ShareItem } = $props();

	let access = $state<LinkAccess | null>(null);
	let busy = $state(false);

	const options = $derived.by(() => {
		const all = choices(share.item_type);
		return access === 'custom' ? [...all, access] : all;
	});

	const texts = $derived<Record<LinkAccess, string>>({
		read: t('share.link_access_read', 'View only'),
		edit: t('share.link_access_edit', 'View and edit'),
		drop: t('share.link_access_drop', 'Upload only'),
		request: t('share.link_access_request', 'Request files, a folder for each name'),
		custom: t('share.link_access_custom', 'Set by another app')
	});

	$effect(() => {
		const id = share.id;
		let current = true;
		accessOf(id)
			.then((a) => {
				if (current) access = a;
			})
			.catch(() => {
				/* Without it the link is shown as it always was. */
			});
		return () => {
			current = false;
		};
	});

	async function choose(e: Event & { currentTarget: HTMLSelectElement }) {
		const select = e.currentTarget;
		const wanted = select.value as LinkAccess;
		if (wanted === access || wanted === 'custom') return;
		busy = true;
		try {
			await setAccess(share.id, wanted);
			access = wanted;
		} catch (err) {
			select.value = access ?? 'read';
			errorToast(err);
		} finally {
			busy = false;
		}
	}
</script>

{#if access}
	<select
		class="link-access"
		data-testid="share-dialog-link-access-{share.id}"
		aria-label={t('share.link_access', 'What visitors of this link may do')}
		title={t('share.link_access', 'What visitors of this link may do')}
		value={access}
		disabled={busy}
		onchange={choose}
	>
		{#each options as o (o)}
			<option value={o}>{texts[o]}</option>
		{/each}
	</select>
{/if}

<style>
	.link-access {
		max-width: 12rem;
		padding: var(--space-1) var(--space-2);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-sm);
		background: var(--color-bg-input);
		color: var(--color-text);
		font-size: var(--text-sm);
	}
</style>
