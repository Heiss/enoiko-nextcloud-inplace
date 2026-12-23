<script lang="ts">
	/**
	 * Shown while an administrator is signed in as someone else (decision
	 * `inplace/docs/decisions/nc-impersonate.md`), with the way back.
	 * Nextcloud puts the same "logout" in the user menu; a banner keeps it
	 * in sight, so nobody forgets whose account they are acting in.
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import type { ImpersonatorDto } from '$lib/api/generated/openapi/types.gen';
	import { AFTER_SWITCH, currentImpersonator, endImpersonation } from './impersonate';

	let { username }: { username: string } = $props();

	let impersonator = $state<ImpersonatorDto | null>(null);
	let busy = $state(false);
	let error = $state('');

	onMount(() => {
		// An ordinary session answers `null`; a failure shows nothing,
		// as there is nothing to go back to that we know of.
		currentImpersonator()
			.then((i) => (impersonator = i))
			.catch(() => (impersonator = null));
	});

	async function back() {
		busy = true;
		error = '';
		try {
			await endImpersonation();
			window.location.assign(AFTER_SWITCH);
		} catch (e) {
			error = errorMessage(e);
			busy = false;
		}
	}
</script>

{#if impersonator}
	<div class="impersonation" role="status" data-testid="impersonation-banner">
		<Icon name="user" />
		<span class="impersonation__text">
			{t(
				'inplace.impersonation.active',
				{ user: username, admin: impersonator.username },
				'You are signed in as {{user}}. {{admin}} started this impersonation.'
			)}
		</span>
		{#if error}<span class="impersonation__error">{error}</span>{/if}
		<button class="impersonation__back" type="button" disabled={busy} onclick={back}>
			{t('inplace.impersonation.back', { admin: impersonator.username }, 'Back to {{admin}}')}
		</button>
	</div>
{/if}

<style>
	.impersonation {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2) var(--space-3);
		align-items: center;
		padding: var(--space-3) var(--space-4);
		margin-bottom: var(--space-4);
		background: var(--color-warning-bg);
		border: 1px solid var(--color-warning-border);
		border-radius: var(--radius-md);
	}

	.impersonation__text {
		flex: 1 1 auto;
	}

	.impersonation__error {
		color: var(--color-error-text);
	}

	.impersonation__back {
		padding: var(--space-1) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-surface);
		color: inherit;
		cursor: pointer;
	}
</style>
