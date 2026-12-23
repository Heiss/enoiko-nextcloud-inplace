<script lang="ts">
	/** Whether the recipient of a share may share the item on (inplace layer). */
	import type { ShareRole } from '$lib/api/endpoints/grants';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorToast } from '$lib/utils/errors';
	import type { SharingOn } from './sharingOn.svelte';

	let { sharing, grant, role }: { sharing: SharingOn; grant: string; role: ShareRole } = $props();

	let busy = $state(false);
	const on = $derived(sharing.on(grant));
	const label = $derived(
		on
			? t('share.may_share_on', 'May share it on. Click to stop that')
			: t('share.may_share_off', 'May not share it on. Click to allow it')
	);

	async function toggle() {
		busy = true;
		try {
			await sharing.set(grant, !on);
		} catch (e) {
			errorToast(e);
		} finally {
			busy = false;
		}
	}
</script>

{#if sharing.switchable(role)}
	<button
		class="btn-action"
		class:btn-action--on={on}
		data-testid="share-dialog-may-share-{grant}"
		aria-pressed={on}
		title={label}
		aria-label={label}
		disabled={busy}
		onclick={toggle}
	>
		<Icon name="share-alt" />
	</button>
{/if}

<style>
	.btn-action--on {
		color: var(--color-accent);
	}
</style>
