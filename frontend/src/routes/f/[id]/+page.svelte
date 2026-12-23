<script lang="ts">
	// inplace layer: Nextcloud's links to a file (src/lib/inplace/fileLinks.ts).
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import type { Pathname } from '$app/types';
	import { pageForLink } from '$lib/inplace/fileLinks';
	import { session } from '$lib/stores/session.svelte';
	import { resolveDynamic } from '$lib/utils/appPath';

	$effect(() => {
		// The layout is about to send the reader to the login page and back here.
		// Asking now would end in 401, and the client's answer to that is the
		// login page without the way back.
		if (!session.isAuthenticated) return;
		let current = true;
		void pageForLink(page.params.id ?? '', page.url.searchParams.get('dir')).then((to) => {
			// `resolveDynamic` IS `resolve`; the rule cannot follow the helper.
			// eslint-disable-next-line svelte/no-navigation-without-resolve
			if (current) void goto(resolveDynamic(to as Pathname), { replaceState: true });
		});
		return () => (current = false);
	});
</script>
