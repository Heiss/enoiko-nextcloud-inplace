<script lang="ts">
	/**
	 * Rules that tag files on their own — inplace layer, decision
	 * `inplace/docs/decisions/nc-flow.md`. Nextcloud's "Flow" settings for
	 * automated tagging: on the admin page the rules for everyone, on the
	 * profile page one's own.
	 */
	import { onMount } from 'svelte';
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import type {
		TagRuleCheckDto,
		TagRuleCheckKind,
		TagRuleDto,
		TagRuleEvent,
		TagRulesDto
	} from '$lib/api/generated/openapi/types.gen';
	import {
		EVENTS,
		KINDS,
		NAMED,
		OPERATORS,
		bodyOf,
		draftOf,
		example,
		loadTagRules,
		newCheck,
		newDraft,
		readSpan,
		removeTagRule,
		ruleReady,
		ruleZone,
		saveTagRule,
		writeSpan,
		type Draft,
		type RuleScope,
		type Span
	} from './tagRules';

	let { scope }: { scope: RuleScope } = $props();

	const uid = $props.id();
	const zone = ruleZone();

	let data = $state<TagRulesDto | null>(null);
	/** The rule in the form. */
	let draft = $state<Draft | null>(null);
	let busy = $state(false);
	let error = $state('');

	const kindLabels: Record<TagRuleCheckKind, () => string> = {
		FileName: () => t('tag_rules.kind_name', 'File name'),
		FileMimeType: () => t('tag_rules.kind_type', 'File type (MIME)'),
		FileSize: () => t('tag_rules.kind_size', 'File size'),
		FileSystemTags: () => t('tag_rules.kind_tag', 'Tag of the file or a folder above it'),
		UserGroupMembership: () => t('tag_rules.kind_group', 'Group of the person'),
		RequestUserAgent: () => t('tag_rules.kind_client', 'App'),
		RequestTime: () => t('tag_rules.kind_time', 'Time of day'),
		RequestRemoteAddress: () => t('tag_rules.kind_address', 'IP address'),
		RequestURL: () => t('tag_rules.kind_url', 'Request URL')
	};

	const operatorLabels: Record<string, () => string> = {
		is: () => t('tag_rules.op_is', 'is'),
		'!is': () => t('tag_rules.op_is_not', 'is not'),
		matches: () => t('tag_rules.op_matches', 'matches the pattern'),
		'!matches': () => t('tag_rules.op_matches_not', 'does not match the pattern'),
		greater: () => t('tag_rules.op_greater', 'more than'),
		'!greater': () => t('tag_rules.op_at_most', 'at most'),
		less: () => t('tag_rules.op_less', 'less than'),
		'!less': () => t('tag_rules.op_at_least', 'at least'),
		in: () => t('tag_rules.op_between', 'between'),
		'!in': () => t('tag_rules.op_between_not', 'not between'),
		matchesIPv4: () => t('tag_rules.op_range', { version: 'IPv4' }, 'in the {{version}} range'),
		'!matchesIPv4': () =>
			t('tag_rules.op_range_not', { version: 'IPv4' }, 'not in the {{version}} range'),
		matchesIPv6: () => t('tag_rules.op_range', { version: 'IPv6' }, 'in the {{version}} range'),
		'!matchesIPv6': () =>
			t('tag_rules.op_range_not', { version: 'IPv6' }, 'not in the {{version}} range')
	};

	const eventLabels: Record<TagRuleEvent, () => string> = {
		Created: () => t('tag_rules.event_created', 'File created'),
		Written: () => t('tag_rules.event_written', 'Content written, also of a new file'),
		Renamed: () => t('tag_rules.event_renamed', 'File renamed or moved'),
		Copied: () => t('tag_rules.event_copied', 'File copied'),
		Deleted: () => t('tag_rules.event_deleted', 'File or folder deleted'),
		Tagged: () => t('tag_rules.event_tagged', 'File tagged')
	};

	const operatorLabel = (op: string) => operatorLabels[op]?.() ?? op;

	function describe(c: TagRuleCheckDto): string {
		let value = c.value;
		if (c.kind === 'RequestTime') {
			const s = readSpan(c.value, zone);
			value = `${s.from}–${s.to} (${s.zone})`;
		}
		return `${kindLabels[c.kind]()} ${operatorLabel(c.operator)} ${value}`;
	}

	/** What to offer while typing a condition's value. */
	function suggestions(c: TagRuleCheckDto): string[] {
		if (c.kind === 'FileSystemTags') return data?.tags ?? [];
		return c.operator.endsWith('is') ? (NAMED[c.kind] ?? []) : [];
	}

	async function refresh() {
		try {
			data = await loadTagRules(scope);
		} catch (e) {
			error = errorMessage(e);
		}
	}

	onMount(refresh);

	async function run(action: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await action();
			await refresh();
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function open(rule?: TagRuleDto) {
		error = '';
		draft = rule ? draftOf(rule) : newDraft(zone);
	}

	const save = (e: SubmitEvent) => {
		e.preventDefault();
		return run(async () => {
			if (!draft) return;
			await saveTagRule(scope, draft.id, bodyOf(draft));
			draft = null;
		});
	};

	const remove = (rule: TagRuleDto) => {
		const msg = t(
			'tag_rules.delete_confirm',
			'Delete this rule? Tags it has set stay on the files.'
		);
		if (!window.confirm(msg)) return;
		return run(async () => {
			await removeTagRule(scope, rule.id);
			if (draft?.id === rule.id) draft = null;
		});
	};

	function setSpan(c: TagRuleCheckDto, change: Partial<Span>) {
		c.value = writeSpan({ ...readSpan(c.value, zone), ...change });
	}
</script>

<section class="tag-rules" data-testid="tag-rules-{scope}">
	<h2><Icon name="sliders-h" /> {t('tag_rules.title', 'Tag files automatically')}</h2>
	<p class="tag-rules__muted">
		{scope === 'own'
			? t(
					'tag_rules.hint_own',
					'A new or changed file gets the tags of every rule whose conditions it meets. These rules count for what you upload yourself.'
				)
			: t(
					'tag_rules.hint_all',
					'A new or changed file gets the tags of every rule whose conditions it meets. These rules count for all users.'
				)}
	</p>

	{#if data === null}
		{#if !error}<p class="tag-rules__muted">{t('common.loading', 'Loading…')}</p>{/if}
	{:else}
		{#if data.rules.length === 0}
			<p class="tag-rules__muted">{t('tag_rules.none', 'No rules yet.')}</p>
		{:else}
			<ul class="tag-rules__list" data-testid="tag-rules-list">
				{#each data.rules as rule (rule.id)}
					<li class="tag-rules__item">
						<div class="tag-rules__facts">
							{#if rule.name}<strong>{rule.name}</strong>{/if}
							{#each rule.checks as c, i (i)}
								<span>{describe(c)}</span>
							{/each}
							<span class="tag-rules__tags">
								{#each rule.tags as tag (tag)}<span class="tag-rules__tag">{tag}</span>{/each}
							</span>
							{#if rule.command != null}
								<code>{rule.command}</code>
								<span class="tag-rules__muted">
									{rule.events.map((e) => eventLabels[e]()).join(' · ')}
								</span>
							{/if}
							{#if !rule.active}
								<span class="tag-rules__error">
									{rule.command != null
										? t(
												'tag_rules.commands_off',
												'Does nothing, because this server does not allow commands (ENOIKO_NEXTCLOUD_FLOW_SCRIPTS).'
											)
										: t(
												'tag_rules.inactive',
												'Does nothing, because one of its tags was deleted. Edit and save the rule to use it again.'
											)}
								</span>
							{/if}
						</div>
						<button
							type="button"
							class="btn btn-icon"
							data-testid="tag-rules-edit-btn"
							title={t('files.edit', 'Edit')}
							aria-label={t('files.edit', 'Edit')}
							onclick={() => open(rule)}
							disabled={busy}
						>
							<Icon name="pen" />
						</button>
						<button
							type="button"
							class="btn btn-icon"
							data-testid="tag-rules-delete-btn"
							title={t('common.delete', 'Delete')}
							aria-label={t('common.delete', 'Delete')}
							onclick={() => remove(rule)}
							disabled={busy}
						>
							<Icon name="trash" />
						</button>
					</li>
				{/each}
			</ul>
		{/if}

		{#if draft}
			<form class="tag-rules__form" data-testid="tag-rules-form" onsubmit={save}>
				<label class="tag-rules__field">
					<span>{t('tag_rules.name', 'Name (optional)')}</span>
					<input type="text" maxlength="256" bind:value={draft.name} disabled={busy} />
				</label>

				<fieldset class="tag-rules__checks">
					<legend>{t('tag_rules.conditions', 'When all of these apply')}</legend>
					{#each draft.checks as c, i (i)}
						<div class="tag-rules__check">
							<select
								aria-label={t('tag_rules.property', 'Property')}
								data-testid="tag-rules-kind"
								value={c.kind}
								onchange={(e) => {
									if (draft)
										draft.checks[i] = newCheck(e.currentTarget.value as TagRuleCheckKind, zone);
								}}
								disabled={busy}
							>
								{#each KINDS.filter((k) => k !== 'UserGroupMembership' || k === c.kind || data?.groups.length) as kind (kind)}
									<option value={kind}>{kindLabels[kind]()}</option>
								{/each}
							</select>
							<select
								aria-label={t('tag_rules.comparison', 'Comparison')}
								data-testid="tag-rules-operator"
								bind:value={c.operator}
								disabled={busy}
							>
								{#each OPERATORS[c.kind] as op (op)}
									<option value={op}>{operatorLabel(op)}</option>
								{/each}
							</select>
							{#if c.kind === 'RequestTime'}
								{@const span = readSpan(c.value, zone)}
								<span class="tag-rules__span">
									<input
										type="time"
										required
										aria-label={t('tag_rules.from', 'From')}
										value={span.from}
										onchange={(e) => setSpan(c, { from: e.currentTarget.value })}
										disabled={busy}
									/>
									–
									<input
										type="time"
										required
										aria-label={t('tag_rules.to', 'To')}
										value={span.to}
										onchange={(e) => setSpan(c, { to: e.currentTarget.value })}
										disabled={busy}
									/>
									<span class="tag-rules__muted">{span.zone}</span>
								</span>
							{:else if c.kind === 'UserGroupMembership'}
								<select
									aria-label={t('tag_rules.value', 'Value')}
									data-testid="tag-rules-value"
									bind:value={c.value}
									disabled={busy}
								>
									{#each data.groups as group (group)}
										<option value={group}>{group}</option>
									{/each}
								</select>
							{:else}
								<input
									type="text"
									aria-label={t('tag_rules.value', 'Value')}
									data-testid="tag-rules-value"
									placeholder={example(c)}
									list="{uid}-{i}"
									bind:value={c.value}
									disabled={busy}
								/>
								<datalist id="{uid}-{i}">
									{#each suggestions(c) as s (s)}<option value={s}></option>{/each}
								</datalist>
							{/if}
							<button
								type="button"
								class="btn btn-icon"
								title={t('tag_rules.remove_condition', 'Remove condition')}
								aria-label={t('tag_rules.remove_condition', 'Remove condition')}
								onclick={() => draft?.checks.splice(i, 1)}
								disabled={busy || draft.checks.length === 1}
							>
								<Icon name="times" />
							</button>
						</div>
					{/each}
					<button
						type="button"
						class="btn btn-secondary tag-rules__more"
						onclick={() => draft?.checks.push(newCheck('FileName', zone))}
						disabled={busy}
					>
						<Icon name="plus" />
						{t('tag_rules.add_condition', 'Add condition')}
					</button>
				</fieldset>

				{#if data.commands}
					<label class="tag-rules__field">
						<span>{t('tag_rules.action', 'Then')}</span>
						<select data-testid="tag-rules-action" bind:value={draft.action} disabled={busy}>
							<option value="tag">{t('tag_rules.action_tag', 'set tags')}</option>
							<option value="run">{t('tag_rules.action_run', 'run a command')}</option>
						</select>
					</label>
				{/if}

				{#if draft.action === 'run'}
					<fieldset class="tag-rules__checks">
						<legend>{t('tag_rules.events', 'After')}</legend>
						{#each EVENTS as event (event)}
							<label class="tag-rules__event">
								<input type="checkbox" value={event} bind:group={draft.events} disabled={busy} />
								{eventLabels[event]()}
							</label>
						{/each}
					</fieldset>
					<label class="tag-rules__field">
						<span>{t('tag_rules.command', 'Command')}</span>
						<input
							type="text"
							data-testid="tag-rules-command"
							placeholder="/scripts/scan %f"
							maxlength="4096"
							bind:value={draft.command}
							disabled={busy}
						/>
						<span class="tag-rules__muted">
							{t(
								'tag_rules.command_hint',
								'It runs on the server. %f is a copy of the file, %n its path, %x its old path, %i its number, %a who did it, %o the owner, %e the event. Do not put quotes around them.'
							)}
						</span>
					</label>
				{:else}
					<label class="tag-rules__field">
						<span>{t('tag_rules.tags', 'Set these tags, separated by commas')}</span>
						<input
							type="text"
							data-testid="tag-rules-tags"
							list="{uid}-tags"
							bind:value={draft.tags}
							disabled={busy}
						/>
						<datalist id="{uid}-tags">
							{#each data.tags as tag (tag)}<option value={tag}></option>{/each}
						</datalist>
					</label>
				{/if}

				<div class="tag-rules__actions">
					<button
						type="button"
						class="btn btn-secondary"
						onclick={() => (draft = null)}
						disabled={busy}
					>
						{t('common.cancel', 'Cancel')}
					</button>
					<button
						type="submit"
						class="btn btn-primary"
						data-testid="tag-rules-save-btn"
						disabled={busy || !ruleReady(draft)}
					>
						{t('common.save', 'Save')}
					</button>
				</div>
			</form>
		{:else}
			<button
				type="button"
				class="btn btn-primary tag-rules__more"
				data-testid="tag-rules-add-btn"
				onclick={() => open()}
				disabled={busy}
			>
				<Icon name="plus" />
				{t('tag_rules.add', 'Add rule')}
			</button>
		{/if}
	{/if}

	{#if error}
		<p class="tag-rules__error" role="alert">{error}</p>
	{/if}
</section>

<style>
	.tag-rules {
		container-type: inline-size;
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
		margin-top: 1.5rem;
		padding: 1.5rem;
		background: var(--color-bg-surface);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
	}

	.tag-rules h2 {
		margin: 0;
		font-size: 1.125rem;
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.tag-rules__muted {
		color: var(--color-text-muted);
		font-size: var(--text-sm);
		margin: 0;
	}

	.tag-rules__list {
		margin: 0;
		padding: 0;
		list-style: none;
	}

	.tag-rules__item {
		display: flex;
		align-items: center;
		gap: 0.5rem;
		padding: 0.5rem 0;
		border-bottom: 1px solid var(--color-border);
	}

	.tag-rules__facts {
		display: flex;
		flex: 1;
		flex-direction: column;
		gap: 0.125rem;
		min-width: 0;
		overflow-wrap: anywhere;
	}

	.tag-rules__tags {
		display: flex;
		flex-wrap: wrap;
		gap: 0.25rem;
	}

	.tag-rules__tag {
		padding: 0 0.5rem;
		border: 1px solid var(--color-border);
		border-radius: var(--radius-lg);
		font-size: var(--text-sm);
	}

	.tag-rules__form {
		display: flex;
		flex-direction: column;
		gap: 0.75rem;
	}

	.tag-rules__field {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}

	.tag-rules__checks {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		min-width: 0;
		margin: 0;
		padding: 0;
		border: 0;
	}

	.tag-rules__check {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 0.5rem;
		align-items: center;
	}

	.tag-rules__check > :not(button) {
		grid-column: 1;
		min-width: 0;
	}

	.tag-rules__check > button {
		grid-column: 2;
		grid-row: 1;
	}

	.tag-rules__event {
		display: flex;
		align-items: center;
		gap: 0.5rem;
	}

	.tag-rules__span {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: 0.25rem;
	}

	.tag-rules__more {
		align-self: flex-start;
	}

	.tag-rules__actions {
		display: flex;
		justify-content: flex-end;
		gap: 0.5rem;
	}

	@container (min-width: 48rem) {
		.tag-rules__check {
			grid-template-columns: 14rem 14rem 1fr auto;
		}

		.tag-rules__check > :not(button),
		.tag-rules__check > button {
			grid-column: auto;
			grid-row: auto;
		}
	}

	.tag-rules__error {
		margin: 0;
		color: var(--color-error-text);
	}
</style>
