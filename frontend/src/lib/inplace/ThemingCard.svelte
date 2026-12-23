<script lang="ts">
	/**
	 * Admin card for the instance's own name, colours and pictures — inplace
	 * layer, decision `inplace/docs/decisions/nc-theming.md`. Nextcloud's
	 * "Theming" settings, for what its apps show of a server.
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import type { ThemingDto, ThemingStateDto } from '$lib/api/generated/openapi/types.gen';
	import {
		PICTURE_TYPES,
		loadTheming,
		pictureUrl,
		removePicture,
		saveTheming,
		uploadPicture,
		type Picture
	} from './theming';

	/** What the server answers without a colour of its own. */
	const DEFAULT_COLOR = '#00679e';

	let theming = $state<ThemingStateDto | null>(null);
	let settings = $state<ThemingDto>({});
	let busy = $state(false);
	let saved = $state(false);
	let error = $state('');

	const texts = $derived([
		{ key: 'name', label: t('theming.name', 'Name'), type: 'text', hint: 'Nextcloud' },
		{ key: 'slogan', label: t('theming.slogan', 'Slogan'), type: 'text', hint: '' },
		{ key: 'url', label: t('theming.url', 'Website'), type: 'url', hint: 'https://' },
		{
			key: 'imprint_url',
			label: t('theming.imprint', 'Legal notice'),
			type: 'url',
			hint: 'https://'
		},
		{
			key: 'privacy_url',
			label: t('theming.privacy', 'Privacy policy'),
			type: 'url',
			hint: 'https://'
		}
	] as const);

	const colors = $derived([
		{ key: 'primary_color', label: t('theming.primary_color', 'Main colour') },
		{ key: 'background_color', label: t('theming.background_color', 'Background colour') }
	] as const);

	const pictures = $derived<{ kind: Picture; label: string; set: boolean }[]>([
		{ kind: 'logo', label: t('theming.logo', 'Logo'), set: theming?.has_logo ?? false },
		{
			kind: 'background',
			label: t('theming.background', 'Background picture'),
			set: theming?.has_background ?? false
		}
	]);

	onMount(async () => {
		try {
			theming = await loadTheming();
			settings = { ...theming.settings };
		} catch (e) {
			error = errorMessage(e);
		}
	});

	async function run(action: () => Promise<ThemingStateDto>) {
		busy = true;
		saved = false;
		error = '';
		try {
			theming = await action();
			saved = true;
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	const save = (e: SubmitEvent) => {
		e.preventDefault();
		return run(async () => {
			const next = await saveTheming(settings);
			settings = { ...next.settings };
			return next;
		});
	};

	const choose = (kind: Picture, input: HTMLInputElement) => {
		const file = input.files?.[0];
		input.value = '';
		if (file) return run(() => uploadPicture(kind, file));
	};
</script>

<section class="theming-card" data-testid="admin-theming">
	<h2><Icon name="palette" /> {t('theming.title', 'Name and colours in the apps')}</h2>
	<p class="theming-card__muted">
		{t(
			'theming.hint',
			'What the Nextcloud apps on phones and computers show of this server. Empty fields have the default.'
		)}
	</p>

	{#if theming}
		<form class="theming-card__form" onsubmit={save}>
			{#each texts as f (f.key)}
				<label>
					<span>{f.label}</span>
					<input
						type={f.type}
						placeholder={f.hint}
						data-testid="admin-theming-{f.key}"
						bind:value={settings[f.key]}
						disabled={busy}
					/>
				</label>
			{/each}
			{#each colors as c (c.key)}
				<div class="theming-card__row">
					<label>
						<span>{c.label}</span>
						<input
							type="color"
							data-testid="admin-theming-{c.key}"
							bind:value={
								() => settings[c.key] || settings.primary_color || DEFAULT_COLOR,
								(v) => (settings[c.key] = v)
							}
							disabled={busy}
						/>
					</label>
					{#if settings[c.key]}
						<button
							type="button"
							class="btn btn-secondary btn-sm"
							onclick={() => (settings[c.key] = '')}
							disabled={busy}
						>
							{t('theming.default', 'Use default')}
						</button>
					{/if}
				</div>
			{/each}
			<button
				type="submit"
				class="btn btn-primary"
				data-testid="admin-theming-save"
				disabled={busy}
			>
				{t('theming.save', 'Save name and colours')}
			</button>
		</form>

		{#each pictures as p (p.kind)}
			<div class="theming-card__row">
				<label>
					<span>{p.label}</span>
					<input
						type="file"
						accept={PICTURE_TYPES}
						data-testid="admin-theming-{p.kind}"
						onchange={(e) => choose(p.kind, e.currentTarget)}
						disabled={busy}
					/>
				</label>
				{#if p.set}
					<img
						class="theming-card__picture"
						src={pictureUrl(p.kind, theming.revision)}
						alt={p.label}
					/>
					<button
						type="button"
						class="btn btn-secondary btn-sm"
						data-testid="admin-theming-{p.kind}-default"
						onclick={() => run(() => removePicture(p.kind))}
						disabled={busy}
					>
						{t('theming.default', 'Use default')}
					</button>
				{/if}
			</div>
		{/each}
	{/if}

	{#if saved}
		<p role="status">{t('theming.saved', 'Saved. The apps show it the next time they connect.')}</p>
	{/if}
	{#if error}
		<p class="theming-card__error" role={theming ? 'alert' : undefined}>{error}</p>
	{/if}
</section>

<style>
	.theming-card {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		max-width: var(--measure-prose);
		margin-top: 1.5rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.theming-card h2 {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		margin: 0;
		font-size: 1.125rem;
	}

	.theming-card__muted {
		margin: 0;
		color: var(--color-text-muted);
		font-size: var(--text-sm);
	}

	.theming-card__form {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.theming-card label {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.theming-card input:is([type='text'], [type='url']) {
		min-height: var(--density-control-h);
		padding: var(--space-2) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		background: var(--color-bg-surface);
		color: var(--color-text);
		font: inherit;
	}

	.theming-card__form .btn-primary {
		align-self: flex-start;
	}

	.theming-card__row {
		display: flex;
		flex-wrap: wrap;
		align-items: flex-end;
		gap: 0.75rem;
	}

	.theming-card__picture {
		max-width: 8rem;
		max-height: 3rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-sm);
	}

	.theming-card__error {
		margin: 0;
		color: var(--color-error-text);
	}
</style>
