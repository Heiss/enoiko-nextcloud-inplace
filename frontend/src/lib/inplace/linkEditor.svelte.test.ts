import { flushSync } from 'svelte';
import { expect, it, vi } from 'vitest';
import { linkEditor } from './linkEditor.svelte';

const ancestors = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/endpoints/folders', () => ({ getFolderAncestors: ancestors }));
vi.mock('./linkUploads', async (original) => ({
	...(await original<object>()),
	rightsOf: async () => ({ read: true, create: true, update: true, delete: true })
}));

// Found in the browser: the effect read the path it had set, so it threw its
// own answer away and asked again without end, and a subfolder of the link had
// no buttons.
it('knows where a subfolder is, and asks once', async () => {
	ancestors.mockResolvedValue({
		ancestors: [
			{ id: 'r', name: 'Shared' },
			{ id: 'a', name: 'Sub' }
		]
	});
	let editor!: ReturnType<typeof linkEditor>;
	const stop = $effect.root(() => {
		editor = linkEditor({
			token: () => 't',
			root: () => 'r',
			folder: () => 'a',
			reload: async () => {}
		});
	});
	await editor.load();
	flushSync();
	await vi.waitFor(() => expect(editor.path).toBe('Sub'));
	flushSync();
	await Promise.resolve();
	expect(editor.path).toBe('Sub');
	expect(ancestors).toHaveBeenCalledTimes(1);
	stop();
});
