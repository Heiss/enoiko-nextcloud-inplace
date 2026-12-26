<script lang="ts">
	/**
	 * Uploading through a public link: the button on the page of a link that
	 * can be edited, and the whole page of one that only takes uploads
	 * (inplace layer, decision
	 * `inplace/docs/decisions/nc-resharing-and-link-uploads.md`).
	 */
	import { t } from '$lib/i18n/index.svelte';
	import Icon from '$lib/icons/Icon.svelte';
	import { ui } from '$lib/stores/ui.svelte';
	import { readDroppedUpload } from '$lib/utils/droppedEntries';
	import { join, makeFolders, upload } from './linkUploads';

	interface Props {
		token: string;
		/** Where to, below the shared folder. */
		path?: string;
		/** The visitor sees nothing of the folder, only this. */
		alone?: boolean;
		name?: string;
		/** Nobody uploads without saying who they are. */
		asksName?: boolean;
		onuploaded?: () => unknown;
	}
	let {
		token,
		path = '',
		alone = false,
		name = '',
		asksName = false,
		onuploaded
	}: Props = $props();

	let input = $state<HTMLInputElement>();
	let busy = $state(false);
	let done = $state(0);
	let total = $state(0);
	let fraction = $state(0);
	let nickname = $state('');
	let over = $state(false);
	let whoInput = $state<HTMLInputElement>();
	let sent = $state<{ name: string; ok: boolean }[]>([]);

	/** Whether an upload has the name it needs; asks for it if not. */
	function named(): boolean {
		if (!asksName || nickname.trim()) return true;
		whoInput?.focus();
		whoInput?.reportValidity();
		return false;
	}

	async function take(entries: { file: File; relativePath: string }[]) {
		if (busy || entries.length === 0 || !named()) return;
		busy = true;
		done = 0;
		total = entries.length;
		const to = path;
		// Folders first, once each. A link that shows nothing makes them itself.
		const folders: string[] = [];
		let failed = 0;
		try {
			for (const { file, relativePath } of entries) {
				fraction = 0;
				let ok = true;
				try {
					const dir = relativePath.split('/').slice(0, -1).join('/');
					if (dir && !alone && !folders.includes(dir)) {
						await makeFolders(token, join(to, dir));
						folders.push(dir);
					}
					await upload(token, join(to, relativePath), file, (f) => (fraction = f), nickname);
				} catch {
					ok = false;
					failed++;
				}
				if (alone) sent = [...sent, { name: relativePath, ok }];
				done++;
			}
		} finally {
			busy = false;
		}
		if (failed === 0) ui.notify(t('files.uploaded', 'Upload complete'), 'success');
		else if (failed === entries.length)
			ui.notify(t('files.upload_failed', 'Upload failed'), 'error');
		else
			ui.notify(
				t(
					'files.uploaded_partial',
					{ ok: entries.length - failed, failed },
					'{{ok}} uploaded, {{failed}} failed'
				),
				'error'
			);
		await onuploaded?.();
	}

	/** Files dropped on the page around this. */
	export async function drop(e: DragEvent) {
		e.preventDefault();
		over = false;
		if (!e.dataTransfer) return;
		const { tree, files } = await readDroppedUpload(e.dataTransfer);
		await take(tree ?? files.map((file) => ({ file, relativePath: file.name })));
	}

	function chosen() {
		const files = Array.from(input?.files ?? []);
		if (input) input.value = '';
		void take(files.map((file) => ({ file, relativePath: file.name })));
	}
</script>

{#snippet button()}
	<button
		type="button"
		class="link-upload__btn"
		data-testid="public-share-upload-btn"
		disabled={busy}
		onclick={() => named() && input?.click()}
	>
		<Icon name="cloud-upload-alt" />
		{busy
			? t('files.uploading_n', { done, total }, 'Uploading {{done}}/{{total}} files…')
			: t('actions.upload_files', 'Upload files')}
	</button>
	<input
		bind:this={input}
		type="file"
		multiple
		hidden
		data-testid="public-share-upload-input"
		onchange={chosen}
	/>
{/snippet}

{#if alone}
	<!-- The label for the drop is the button in it; dropping is the shortcut. -->
	<div
		class="link-upload"
		class:link-upload--over={over}
		data-testid="public-share-drop"
		role="group"
		aria-labelledby="link-upload-title"
		ondragover={(e) => {
			e.preventDefault();
			over = true;
		}}
		ondragleave={() => (over = false)}
		ondrop={drop}
	>
		<Icon name="cloud-upload-alt" class="link-upload__icon" />
		<h1 id="link-upload-title">
			{t('share.drop_title', { name }, 'Upload files to “{{name}}”')}
		</h1>
		<p class="link-upload__hint">
			{t('share.drop_hint', 'Only the owner of the folder sees what you upload.')}
		</p>
		<label class="link-upload__who">
			{asksName
				? t('share.drop_name_needed', 'Your name')
				: t('share.drop_name', 'Your name (optional)')}
			<input
				bind:this={whoInput}
				required={asksName}
				type="text"
				data-testid="public-share-nickname"
				maxlength="60"
				autocomplete="name"
				disabled={busy}
				bind:value={nickname}
			/>
		</label>
		{@render button()}
		{#if busy}
			<progress max="1" value={fraction}></progress>
		{/if}
		{#if sent.length > 0}
			<ul class="link-upload__sent" data-testid="public-share-sent">
				{#each sent as s, i (i)}
					<li>
						<Icon name={s.ok ? 'check' : 'times'} />
						{s.name}
						{#if !s.ok}
							<span class="link-upload__failed">{t('files.upload_failed', 'Upload failed')}</span>
						{/if}
					</li>
				{/each}
			</ul>
		{/if}
	</div>
{:else}
	{@render button()}
	{#if busy}
		<progress max="1" value={fraction}></progress>
	{/if}
{/if}

<style>
	.link-upload {
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--space-4);
		padding: var(--space-8) var(--space-6);
		border: 2px dashed var(--color-border);
		border-radius: var(--radius-lg);
		text-align: center;
	}

	.link-upload--over {
		border-color: var(--color-accent);
	}

	.link-upload :global(.link-upload__icon) {
		font-size: 3rem;
		color: var(--color-text-secondary);
	}

	.link-upload__hint {
		color: var(--color-text-secondary);
	}

	.link-upload__who {
		display: flex;
		flex-direction: column;
		gap: var(--space-1);
		width: min(20rem, 100%);
		color: var(--color-text-secondary);
		font-size: var(--text-sm);
		text-align: start;
	}

	.link-upload__who input {
		padding: var(--space-2);
		border: 1px solid var(--color-border);
		border-radius: var(--radius-md);
		background: var(--color-bg-input);
		color: var(--color-text);
	}

	.link-upload__btn {
		font: inherit;
		display: inline-flex;
		align-items: center;
		gap: var(--space-2);
		padding: var(--space-2) var(--space-4);
		border: none;
		border-radius: var(--radius-md);
		background: var(--color-accent);
		color: var(--color-on-accent);
		cursor: pointer;
	}

	.link-upload__btn:disabled {
		cursor: progress;
		opacity: 0.7;
	}

	.link-upload__sent {
		margin: 0;
		padding: 0;
		list-style: none;
		text-align: start;
	}

	.link-upload__failed {
		color: var(--color-danger);
	}
</style>
