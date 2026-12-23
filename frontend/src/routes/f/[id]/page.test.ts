import { render, waitFor } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';

const { goto, pageForLink, session } = vi.hoisted(() => ({
	goto: vi.fn(),
	pageForLink: vi.fn(async () => '/files/d?file=f'),
	session: { isAuthenticated: false }
}));
vi.mock('$app/navigation', () => ({ goto }));
vi.mock('$app/state', () => ({
	page: { params: { id: '162' }, url: new URL('https://example.test/f/162') }
}));
vi.mock('$lib/inplace/fileLinks', () => ({ pageForLink }));
vi.mock('$lib/stores/session.svelte', () => ({ session }));

import FileLinkPage from './+page.svelte';

// Found in the browser: the page asked before the reader had signed in, and
// the 401 replaced `/login?redirect=/f/162` by a login page that forgot the link.
it('asks for the file only once the reader is signed in', async () => {
	const { unmount } = render(FileLinkPage);
	await Promise.resolve();
	expect(pageForLink).not.toHaveBeenCalled();
	unmount();

	session.isAuthenticated = true;
	render(FileLinkPage);
	await waitFor(() => expect(goto).toHaveBeenCalledWith('/files/d?file=f', { replaceState: true }));
	expect(pageForLink).toHaveBeenCalledWith('162', null);
});
