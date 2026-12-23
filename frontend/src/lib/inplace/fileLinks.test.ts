import { beforeEach, describe, expect, it, vi } from 'vitest';

const find = vi.fn();
const findFolder = vi.fn();
vi.mock('$lib/api/generated/openapi/sdk.gen', () => ({
	findNextcloudFile: find,
	findNextcloudFolder: findFolder
}));

const { pageForLink } = await import('./fileLinks');

beforeEach(() => find.mockReset());

describe('pageForLink', () => {
	it('opens the file in its folder, or the folder', async () => {
		find.mockResolvedValueOnce({ folder_id: 'd', file_id: 'f' });
		expect(await pageForLink('162')).toBe('/files/d?file=f');
		find.mockResolvedValueOnce({ folder_id: 'd' });
		expect(await pageForLink('161')).toBe('/files/d');
	});

	it('leads to the shares when the folder is not the reader’s to see', async () => {
		find.mockResolvedValueOnce({ file_id: 'f' });
		expect(await pageForLink('162')).toBe('/shared-with-me');
	});

	it('finds a folder by its path', async () => {
		findFolder.mockResolvedValueOnce({ folder_id: 'd' });
		expect(await pageForLink('dir', '/Documents')).toBe('/files/d');
		expect(findFolder).toHaveBeenCalledWith({ query: { dir: '/Documents' }, throwOnError: true });
	});

	// As Nextcloud: no error page, which would tell that the number exists.
	it('opens the files for anything else', async () => {
		find.mockRejectedValueOnce(new Error('404'));
		expect(await pageForLink('99')).toBe('/files');
		expect(await pageForLink('../admin')).toBe('/files');
		expect(find).toHaveBeenCalledTimes(1);
	});
});
