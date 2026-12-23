<script lang="ts">
	/**
	 * What one says about oneself — inplace layer, decision
	 * `inplace/docs/decisions/nc-profile.md`. Nextcloud's "Personal info":
	 * each field with who sees it, and the switch for the profile page.
	 */
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { ui } from '$lib/stores/ui.svelte';
	import { ApiError } from '$lib/api/client';
	import { errorMessage } from '$lib/utils/errors';
	import type { OwnProfileDto, ProfileFieldDto } from '$lib/api/generated/openapi/types.gen';
	import { changesOf, loadOwnProfile, saveOwnProfile } from './profile';

	let data = $state<OwnProfileDto | null>(null);
	let fields = $state<ProfileFieldDto[]>([]);
	let busy = $state(false);
	let error = $state('');

	const labels: Record<string, () => string> = {
		avatar: () => t('nc_profile.avatar', 'Profile picture'),
		displayname: () => t('nc_profile.displayname', 'Display name'),
		email: () => t('nc_profile.email', 'Email'),
		phone: () => t('nc_profile.phone', 'Phone number'),
		address: () => t('nc_profile.address', 'Address'),
		birthdate: () => t('nc_profile.birthdate', 'Date of birth'),
		website: () => t('nc_profile.website', 'Website'),
		twitter: () => 'X (Twitter)',
		bluesky: () => 'Bluesky',
		fediverse: () => 'Fediverse',
		organisation: () => t('nc_profile.organisation', 'Organisation'),
		role: () => t('nc_profile.role', 'Role'),
		headline: () => t('nc_profile.headline', 'Headline'),
		biography: () => t('nc_profile.biography', 'About me'),
		pronouns: () => t('nc_profile.pronouns', 'Pronouns'),
		timezone: () => t('nc_profile.timezone', 'Time zone')
	};
	const label = (name: string) => labels[name]?.() ?? name;

	const examples: Record<string, string> = {
		phone: '+49 151 12345678',
		website: 'https://example.com',
		twitter: '@name',
		bluesky: 'name.bsky.social',
		fediverse: '@name@example.social',
		timezone: 'Europe/Berlin'
	};
	const types: Record<string, string> = { phone: 'tel', website: 'url', birthdate: 'date' };

	/** Changed elsewhere; only who sees them is chosen here. */
	const ELSEWHERE = ['avatar', 'email'];

	const zones = Intl.supportedValuesOf?.('timeZone') ?? [];

	const enabled = $derived(fields.find((f) => f.name === 'profile_enabled'));
	const isOn = $derived(enabled?.value === '1' || enabled?.value === 'true');
	const shown = $derived(fields.filter((f) => f.name !== 'profile_enabled'));
	const changes = $derived(data ? changesOf(data.fields, fields) : []);

	function take(profile: OwnProfileDto) {
		data = profile;
		fields = profile.fields.map((f) => ({ ...f }));
	}

	onMount(async () => {
		try {
			take(await loadOwnProfile());
		} catch (e) {
			error = errorMessage(e);
		}
	});

	async function save(e: SubmitEvent) {
		e.preventDefault();
		busy = true;
		error = '';
		try {
			take(await saveOwnProfile(changes));
			ui.notify(t('nc_profile.saved', 'Profile saved.'), 'success');
		} catch (e) {
			// The server names the field that cannot say that.
			const field = e instanceof ApiError && e.status === 400 ? labels[e.message]?.() : undefined;
			error = field
				? t('nc_profile.invalid', { field }, 'This is not valid: {{field}}')
				: errorMessage(e);
		} finally {
			busy = false;
		}
	}
</script>

<div class="profile-fields" data-testid="profile-fields-card">
	<h2><Icon name="user" /> {t('nc_profile.title', 'Personal details')}</h2>
	<p class="profile-fields__muted">
		{t(
			'nc_profile.hint',
			'Other people on this server see this on your profile page. For each entry you decide who.'
		)}
	</p>

	{#if data}
		<form class="profile-fields__form" onsubmit={save}>
			{#if enabled}
				<label class="profile-fields__switch">
					<input
						type="checkbox"
						data-testid="profile-fields-enabled"
						checked={isOn}
						onchange={(e) => (enabled.value = e.currentTarget.checked ? '1' : '0')}
						disabled={busy}
					/>
					<span>{t('nc_profile.enabled', 'Show my profile page')}</span>
					{#if isOn}
						<a href={resolve('/u/[uid]', { uid: data.uid })} data-testid="profile-fields-page">
							{t('nc_profile.view', 'View my profile page')}
						</a>
					{/if}
				</label>
			{/if}

			{#each shown as field (field.name)}
				<div class="profile-fields__row">
					<label class="profile-fields__field">
						<span>{label(field.name)}</span>
						{#if ELSEWHERE.includes(field.name)}
							<span class="profile-fields__muted">{field.value || '—'}</span>
						{:else if field.name === 'biography'}
							<textarea
								rows="4"
								maxlength="2048"
								data-testid="profile-fields-biography"
								bind:value={field.value}
								disabled={busy}></textarea>
						{:else}
							<input
								type={types[field.name] ?? 'text'}
								maxlength={field.name === 'displayname' ? 64 : 2048}
								required={field.name === 'displayname'}
								placeholder={examples[field.name]}
								list={field.name === 'timezone' ? 'profile-fields-zones' : undefined}
								data-testid="profile-fields-{field.name}"
								bind:value={field.value}
								disabled={busy}
							/>
						{/if}
					</label>
					{#if field.visibility}
						<label class="profile-fields__field">
							<span>{t('nc_profile.visible', 'Who sees it')}</span>
							<select
								aria-label="{label(field.name)}: {t('nc_profile.visible', 'Who sees it')}"
								data-testid="profile-fields-{field.name}-visibility"
								bind:value={field.visibility}
								disabled={busy}
							>
								<option value="show">{t('nc_profile.show', 'Everyone')}</option>
								<option value="show_users_only">
									{t('nc_profile.show_users_only', 'People with an account')}
								</option>
								<option value="hide">{t('nc_profile.hide', 'Nobody')}</option>
							</select>
						</label>
					{/if}
				</div>
			{/each}
			<datalist id="profile-fields-zones">
				{#each zones as zone (zone)}<option value={zone}></option>{/each}
			</datalist>

			{#if error}<p class="alert alert--error" role="alert">{error}</p>{/if}
			<div class="profile-fields__actions">
				<button
					type="submit"
					class="btn btn-primary"
					data-testid="profile-fields-save-btn"
					disabled={busy || changes.length === 0}
				>
					{t('common.save', 'Save')}
				</button>
			</div>
		</form>
	{:else if error}
		<p class="alert alert--error" role="alert">{error}</p>
	{:else}
		<p>{t('common.loading', 'Loading…')}</p>
	{/if}
</div>

<style>
	.profile-fields {
		container-type: inline-size;
		display: flex;
		flex-direction: column;
		gap: var(--space-3);
		margin-top: 1.5rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.profile-fields h2 {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin: 0;
		font-size: 1.125rem;
	}

	.profile-fields p {
		margin: 0;
	}

	.profile-fields__muted {
		color: var(--color-text-muted);
	}

	.profile-fields__form {
		display: flex;
		flex-direction: column;
		gap: var(--space-3);
	}

	.profile-fields__switch {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--space-2);
	}

	.profile-fields__row {
		display: grid;
		gap: var(--space-2);
	}

	.profile-fields__field {
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		min-width: 0;
	}

	.profile-fields__actions {
		display: flex;
		justify-content: flex-end;
	}

	@container (min-width: 40rem) {
		.profile-fields__row {
			grid-template-columns: minmax(0, 1fr) 14rem;
			align-items: start;
		}
	}
</style>
