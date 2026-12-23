<script lang="ts">
	/** When to be reminded of a file or folder: Nextcloud's presets, or any time. */
	import Button from '$lib/components/Button.svelte';
	import Modal from '$lib/components/Modal.svelte';
	import { t } from '$lib/i18n/index.svelte';
	import { ui } from '$lib/stores/ui.svelte';
	import { errorMessage } from '$lib/utils/errors';
	import {
		clearReminder,
		localInput,
		presets,
		remind,
		reminderOf,
		type PresetKey,
		type ReminderKind
	} from './reminders';

	interface Props {
		open: boolean;
		item: { id: string; name: string; kind: ReminderKind } | null;
	}

	let { open = $bindable(), item }: Props = $props();

	let now = $state(new Date());
	let due = $state<Date | null>(null);
	let custom = $state('');
	let busy = $state(false);
	let error = $state('');

	const labels: Record<PresetKey, () => string> = {
		later_today: () => t('reminders.later_today', 'Later today'),
		tomorrow: () => t('reminders.tomorrow', 'Tomorrow'),
		weekend: () => t('reminders.weekend', 'This weekend'),
		next_week: () => t('reminders.next_week', 'Next week')
	};

	const when = (at: Date) =>
		at.toLocaleString(undefined, {
			weekday: 'short',
			day: 'numeric',
			month: 'short',
			hour: 'numeric',
			minute: '2-digit'
		});

	$effect(() => {
		if (!open || !item) return;
		const { kind, id } = item;
		let current = true;
		now = new Date();
		due = null;
		custom = '';
		error = '';
		reminderOf(kind, id).then(
			(at) => {
				if (!current) return;
				due = at;
				if (at && !custom) custom = localInput(at);
			},
			(e) => {
				if (current) error = errorMessage(e);
			}
		);
		return () => (current = false);
	});

	async function change(done: string, how: () => Promise<void>) {
		busy = true;
		error = '';
		try {
			await how();
			ui.notify(done, 'success');
			open = false;
		} catch (e) {
			error = errorMessage(e);
		} finally {
			busy = false;
		}
	}

	function set(at: Date) {
		if (!item) return;
		const { kind, id, name } = item;
		void change(
			t(
				'reminders.is_set',
				{ name, when: when(at) },
				'You will be reminded of {{name}}: {{when}}.'
			),
			() => remind(kind, id, at)
		);
	}

	function clear() {
		if (!item) return;
		const { kind, id, name } = item;
		void change(t('reminders.cleared', { name }, 'No reminder for {{name}} any more.'), () =>
			clearReminder(kind, id)
		);
	}

	function setCustom(e: SubmitEvent) {
		e.preventDefault();
		if (custom) set(new Date(custom));
	}
</script>

<Modal bind:open title={t('reminders.set', 'Set reminder')}>
	{#if error}
		<p class="reminder__error" role="alert">{error}</p>
	{/if}
	{#if due}
		<p class="reminder__due" data-testid="reminder-due">
			{t('reminders.due', { when: when(due) }, 'Reminder set: {{when}}')}
			<Button variant="secondary" disabled={busy} data-testid="reminder-clear" onclick={clear}>
				{t('reminders.clear', 'Clear reminder')}
			</Button>
		</p>
	{/if}
	<ul class="reminder__presets">
		{#each presets(now) as preset (preset.key)}
			<li>
				<button
					class="reminder__preset"
					disabled={busy}
					data-testid="reminder-{preset.key}"
					onclick={() => set(preset.at)}
				>
					<span>{labels[preset.key]()}</span>
					<span class="reminder__when">{when(preset.at)}</span>
				</button>
			</li>
		{/each}
	</ul>
	<form class="reminder__custom" onsubmit={setCustom}>
		<input
			class="reminder__input"
			type="datetime-local"
			aria-label={t('reminders.custom', 'Custom date and time')}
			min={localInput(now)}
			data-testid="reminder-custom"
			bind:value={custom}
		/>
		<Button
			type="submit"
			variant="primary"
			disabled={busy || !custom}
			data-testid="reminder-custom-set"
		>
			{t('reminders.set', 'Set reminder')}
		</Button>
	</form>
</Modal>

<style>
	.reminder__error {
		margin: 0 0 var(--space-2);
		color: var(--color-danger);
	}

	.reminder__due {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: var(--space-2);
		margin: 0 0 var(--space-2);
	}

	.reminder__presets {
		list-style: none;
		margin: 0 0 var(--space-3);
		padding: 0;
	}

	.reminder__preset {
		display: flex;
		justify-content: space-between;
		gap: var(--space-3);
		width: 100%;
		border: none;
		padding: var(--space-2) 0;
		background: none;
		color: var(--color-text);
		text-align: start;
		cursor: pointer;
	}

	.reminder__when {
		color: var(--color-text-muted);
	}

	.reminder__custom {
		display: flex;
		flex-wrap: wrap;
		gap: var(--space-2);
	}

	.reminder__input {
		flex: 1;
		min-width: 0;
		padding: var(--space-2) var(--space-3);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-surface);
		color: var(--color-text);
	}
</style>
