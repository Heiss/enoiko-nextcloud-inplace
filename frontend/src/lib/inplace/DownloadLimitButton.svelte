<script lang="ts">
	/**
	 * Change the download limit of a link that already exists — inplace
	 * layer, decision `inplace/docs/decisions/nc-download-limit.md`.
	 * Upstream's dialog sets it only while creating the link. Asks the way
	 * the password button next to it does.
	 */
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { updateShare } from '$lib/api/endpoints/shares';
	import type { ShareItem } from '$lib/api/types';
	import { errorToast } from '$lib/utils/errors';
	import { limitFrom } from './downloadLimit';

	let { share, onchange }: { share: ShareItem; onchange: () => unknown } = $props();

	const label = $derived(
		t('share.download_limit_prompt', 'How many downloads? (blank for no limit)')
	);

	async function change() {
		const typed = window.prompt(label, share.max_downloads?.toString() ?? '');
		if (typed === null) return;
		const limit = limitFrom(typed);
		if (limit === undefined || limit === share.max_downloads) return;
		try {
			await updateShare(share.id, { maxDownloads: limit });
			await onchange();
		} catch (e) {
			errorToast(e);
		}
	}
</script>

<button
	class="btn-action"
	class:btn-action--on={share.max_downloads !== null}
	data-testid="share-dialog-link-limit-btn-{share.id}"
	title={t('share.download_limit', 'Download limit (optional)')}
	onclick={change}
>
	<Icon name="download" />
</button>

<style>
	.btn-action--on {
		color: var(--color-accent);
	}
</style>
