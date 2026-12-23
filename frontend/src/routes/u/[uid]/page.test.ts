import { render, screen } from '@testing-library/svelte';
import { beforeEach, expect, it, vi } from 'vitest';

const { session, getProfile, getPublicProfile } = vi.hoisted(() => ({
	session: { isAuthenticated: false, isExternalUser: false },
	getProfile: vi.fn(),
	getPublicProfile: vi.fn()
}));
vi.mock('$app/state', () => ({ page: { params: { uid: 'bob' } } }));
vi.mock('$lib/stores/session.svelte', () => ({ session }));
vi.mock('$lib/api/generated/openapi/sdk.gen', () => ({
	getOwnProfile: vi.fn(),
	updateOwnProfile: vi.fn(),
	getProfile,
	getPublicProfile
}));

import ProfilePage from './+page.svelte';

const bob = { uid: 'bob', display_name: 'Bob', links: [], own: false };

beforeEach(() => {
	vi.clearAllMocks();
	getProfile.mockResolvedValue(bob);
	getPublicProfile.mockResolvedValue(bob);
});

// Whoever may not ask for what people with an account see gets the page for
// everybody instead of a refusal.
it.each([
	[false, false, getPublicProfile],
	[true, true, getPublicProfile],
	[true, false, getProfile]
])('signed in %s, external %s', async (isAuthenticated, isExternalUser, asked) => {
	Object.assign(session, { isAuthenticated, isExternalUser });
	render(ProfilePage);
	await screen.findByRole('heading', { name: 'Bob' });
	expect(asked).toHaveBeenCalledOnce();
	expect(getProfile.mock.calls.length + getPublicProfile.mock.calls.length).toBe(1);
});

// The generated client throws the server's error body, not an ApiError: the
// page said "[object Object]" for a name nobody has.
it('says that there is no profile', async () => {
	Object.assign(session, { isAuthenticated: false, isExternalUser: false });
	getPublicProfile.mockRejectedValue({ status: '404', message: 'x', error_type: 'NotFound' });
	render(ProfilePage);
	expect((await screen.findByRole('alert')).textContent).toMatch(/profile/i);
});
