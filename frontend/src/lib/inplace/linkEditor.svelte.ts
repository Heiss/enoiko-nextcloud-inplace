/**
 * Working in a folder behind a public link that allows it (inplace layer,
 * decision `inplace/docs/decisions/nc-resharing-and-link-uploads.md`): what
 * the page of a link offers beyond looking.
 */
import { getFolderAncestors } from '$lib/api/endpoints/folders';
import type { FileItem, FolderItem } from '$lib/api/types';
import type { ContextAction } from '$lib/components/ResourceList.svelte';
import { t } from '$lib/i18n/index.svelte';
import { confirmDialog, promptDialog } from '$lib/stores/dialogs.svelte';
import {
	join,
	makeFolder,
	pathBelow,
	remove,
	rename,
	rightsOf,
	type PublicLinkRightsDto
} from './linkUploads';

interface Page {
	token: () => string;
	/** The shared folder. */
	root: () => string | null;
	/** The one shown. */
	folder: () => string | null;
	reload: () => Promise<void>;
}

const LOOK: PublicLinkRightsDto = { read: true, create: false, update: false, delete: false };

export function linkEditor(page: Page) {
	let rights = $state(LOOK);
	/** Of the folder shown; `null` until it is known, so nothing goes to another. */
	let path = $state<string | null>(null);

	$effect(() => {
		const [root, folder] = [page.root(), page.folder()];
		const top = root !== null && root === folder;
		// Not read back here: the effect would run again for its own answer.
		path = top ? '' : null;
		if (top || !root || !folder || !(rights.create || rights.delete)) return;
		let current = true;
		void getFolderAncestors(folder).then((chain) => {
			if (current) path = pathBelow(root, chain.ancestors);
		});
		return () => {
			current = false;
		};
	});

	/** A dialog that stays open with the reason when it did not work. */
	const attempt = async (what: () => Promise<void>) => {
		try {
			await what();
		} catch {
			throw new Error(t('share.link_edit_failed', 'Could not be done. Perhaps the name is taken.'));
		}
		await page.reload();
	};

	const at = (item: { name: string }) => join(path ?? '', item.name);

	const actions = $derived.by<ContextAction[]>(() => {
		const all: ContextAction[] = [];
		if (path === null) return all;
		if (rights.update && rights.create)
			all.push({
				key: 'rename',
				label: t('actions.rename', 'Rename'),
				icon: 'pen',
				run: (item: FileItem | FolderItem) =>
					void promptDialog({
						title: t('dialogs.rename_title', 'Rename'),
						defaultValue: item.name,
						selectOnOpen: 'name',
						action: (to) =>
							attempt(async () => {
								if (to && to !== item.name && !to.includes('/'))
									await rename(page.token(), at(item), join(path ?? '', to));
							})
					})
			});
		if (rights.delete)
			all.push({
				key: 'delete',
				label: t('actions.delete', 'Delete'),
				icon: 'trash',
				run: (item: FileItem | FolderItem) =>
					void confirmDialog({
						title: t('actions.delete', 'Delete'),
						message: item.name,
						confirmText: t('actions.delete', 'Delete'),
						danger: true,
						action: () => attempt(() => remove(page.token(), at(item)))
					})
			});
		return all;
	});

	return {
		get rights() {
			return rights;
		},
		get path() {
			return path;
		},
		get actions() {
			return actions;
		},
		reload: page.reload,
		/** Without an answer the link can be looked at, as any. */
		async load() {
			rights = await rightsOf(page.token()).catch(() => LOOK);
		},
		newFolder: () =>
			void promptDialog({
				title: t('files.new_folder', 'New folder'),
				placeholder: t('files.new_folder_prompt', 'New folder name'),
				action: (name) =>
					attempt(async () => {
						if (name.trim() && !name.includes('/'))
							await makeFolder(page.token(), join(path ?? '', name.trim()));
					})
			})
	};
}
