import { it, expect, vi, beforeEach } from 'vitest';

vi.mock('./impersonate', async (actual) => ({
	...(await actual<typeof import('./impersonate')>()),
	impersonateUser: vi.fn()
}));

import type { FullUser } from '$lib/api/types';
import { impersonateUser } from './impersonate';
import { impersonateAction } from './impersonateAction';

const user = (last_login_at: string | null) =>
	({ user: { id: 'u1', username: 'alice' }, last_login_at }) as unknown as FullUser;

beforeEach(() => vi.clearAllMocks());

// Regression: Nextcloud refuses oneself and accounts that never signed
// in; the menu must say so instead of offering a click that only fails.
it('is disabled with Nextcloud’s reasons for oneself and never-logged-in accounts', () => {
	const self = impersonateAction(user('2026-01-01T00:00:00Z'), true, vi.fn(), vi.fn());
	expect(self.disabled).toBe(true);
	expect(self.hint).toBe('Cannot impersonate yourself');
	const fresh = impersonateAction(user(null), false, vi.fn(), vi.fn());
	expect(fresh.disabled).toBe(true);
	expect(fresh.hint).toBe('Cannot impersonate the user because it was never logged in');
	const ok = impersonateAction(user('2026-01-01T00:00:00Z'), false, vi.fn(), vi.fn());
	expect(ok.disabled).toBe(false);
	expect(ok.hint).toBeUndefined();
});

it('asks first and does nothing when the admin declines', async () => {
	const confirm = vi.fn().mockResolvedValue(false);
	impersonateAction(user('2026-01-01T00:00:00Z'), false, confirm, vi.fn()).run();
	await vi.waitFor(() => expect(confirm).toHaveBeenCalled());
	expect(impersonateUser).not.toHaveBeenCalled();
});

it('reports a refusal instead of navigating', async () => {
	const err = new Error('User not found');
	vi.mocked(impersonateUser).mockRejectedValue(err);
	const report = vi.fn();
	impersonateAction(
		user('2026-01-01T00:00:00Z'),
		false,
		vi.fn().mockResolvedValue(true),
		report
	).run();
	await vi.waitFor(() => expect(report).toHaveBeenCalledWith(err));
});
