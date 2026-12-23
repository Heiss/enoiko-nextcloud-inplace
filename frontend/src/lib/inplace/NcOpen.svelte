<script lang="ts">
	// Finishes a Nextcloud web address (`/index.php/f/<id>`,
	// `/apps/files/?dir=…`): see ./ncOpen.ts.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { t } from '$lib/i18n/index.svelte';
	import { locateItem, query, target } from './ncOpen';

	let failed = $state(false);

	onMount(async () => {
		const q = query(page.url.searchParams);
		if (!q) {
			await goto(resolve('/files'), { replaceState: true });
			return;
		}
		try {
			const loc = await locateItem(q);
			const openFile = q.fileid !== undefined || page.url.searchParams.get('openfile') === 'true';
			// A path built from the server's ids; resolve() takes route strings only.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			await goto(target(loc, openFile), { replaceState: true });
		} catch {
			failed = true;
		}
	});
</script>

<section class="nc-open">
	{#if failed}
		<p>
			{t('nextcloud.open_missing', 'This file or folder does not exist, or you may not see it.')}
		</p>
		<a href={resolve('/files')}>{t('nextcloud.open_files', 'Go to your files')}</a>
	{:else}
		<p>{t('nextcloud.open_loading', 'Opening…')}</p>
	{/if}
</section>

<style>
	.nc-open {
		padding: 2rem;
	}
</style>
