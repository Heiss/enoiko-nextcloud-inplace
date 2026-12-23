<script lang="ts">
	/**
	 * What someone shows of themselves, at Nextcloud's address of it —
	 * inplace layer, decision `inplace/docs/decisions/nc-profile.md`.
	 */
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import ContentSection from '$lib/components/ContentSection.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import type { ApiErrorBody, PublicProfileDto } from '$lib/api/generated/openapi/types.gen';
	import { isSafeLink, loadProfile } from '$lib/inplace/profile';
	import { session } from '$lib/stores/session.svelte';
	import { userInitials } from '$lib/utils/avatar';
	import { errorMessage } from '$lib/utils/errors';

	const uid = $derived(page.params.uid ?? '');

	let profile = $state<PublicProfileDto | null>(null);
	let error = $state('');

	$effect(() => {
		let current = true;
		profile = null;
		error = '';
		loadProfile(uid, session.isAuthenticated && !session.isExternalUser)
			.then((p) => {
				if (current) profile = p;
			})
			.catch((e: unknown) => {
				if (!current) return;
				error =
					(e as Partial<ApiErrorBody> | null)?.error_type === 'NotFound'
						? t('nc_profile.none', 'There is no profile here.')
						: errorMessage(e);
			});
		return () => {
			current = false;
		};
	});

	const visitor = $derived(!session.isAuthenticated);
	const name = $derived(profile?.display_name ?? profile?.uid ?? uid);
	/** "Baker at Example Bakery" is a different sentence in each language. */
	const work = $derived([profile?.role, profile?.organisation].filter(Boolean).join(' · '));
</script>

<svelte:head><title>{name}</title></svelte:head>

<div
	class="nc-profile-page"
	class:nc-profile-page--visitor={visitor}
	role={visitor ? 'main' : undefined}
>
	<ContentSection title={t('nc_profile.page', 'Profile')}>
		{#if profile}
			<article class="nc-profile" data-testid="nc-profile">
				<header class="nc-profile__head">
					{#if profile.image}
						<img class="nc-profile__picture" src={profile.image} alt="" />
					{:else}
						<span class="nc-profile__picture" aria-hidden="true">{userInitials(name)}</span>
					{/if}
					<div>
						<h2>{name}</h2>
						{#if profile.pronouns}<p class="nc-profile__muted">{profile.pronouns}</p>{/if}
						{#if work}<p>{work}</p>{/if}
						{#if profile.address}<p class="nc-profile__muted">{profile.address}</p>{/if}
					</div>
				</header>
				{#if profile.headline}<h3>{profile.headline}</h3>{/if}
				{#if profile.biography}<p class="nc-profile__text">{profile.biography}</p>{/if}
				{#if profile.links.length}
					<ul class="nc-profile__links">
						{#each profile.links.filter((l) => isSafeLink(l.target)) as link (link.id)}
							<li>
								<Icon name={link.id === 'email' ? 'envelope' : 'link'} />
								<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -->
								<a href={link.target} rel="noopener noreferrer nofollow" target="_blank">
									{link.text}
								</a>
							</li>
						{/each}
					</ul>
				{/if}
				{#if profile.own}
					<a href={resolve('/profile')} data-testid="nc-profile-edit">
						{t('nc_profile.edit', 'Edit my profile')}
					</a>
				{/if}
			</article>
		{:else if error}
			<p role="alert" data-testid="nc-profile-error">{error}</p>
		{:else}
			<p>{t('common.loading', 'Loading…')}</p>
		{/if}
	</ContentSection>
</div>

<style>
	/* The app brings its own frame; a visitor has only this page. */
	.nc-profile-page {
		display: contents;
	}

	.nc-profile-page--visitor {
		display: block;
		width: 100%;
		max-width: 48rem;
		margin: 0 auto;
		padding: var(--space-4);
	}

	.nc-profile {
		display: flex;
		flex-direction: column;
		gap: var(--space-4);
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		overflow-wrap: anywhere;
	}

	.nc-profile h2,
	.nc-profile h3,
	.nc-profile p {
		margin: 0;
	}

	.nc-profile__head {
		display: flex;
		align-items: center;
		gap: var(--space-4);
	}

	.nc-profile__picture {
		flex: none;
		display: grid;
		place-items: center;
		width: 6rem;
		height: 6rem;
		border-radius: 50%;
		object-fit: cover;
		font-size: 2rem;
		color: var(--color-text-muted);
		background: var(--color-border);
	}

	.nc-profile__muted {
		color: var(--color-text-muted);
	}

	.nc-profile__text {
		white-space: pre-line;
	}

	.nc-profile__links {
		display: flex;
		flex-direction: column;
		gap: var(--space-2);
		margin: 0;
		padding: 0;
		list-style: none;
	}
</style>
