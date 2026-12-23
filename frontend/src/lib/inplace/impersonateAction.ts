/**
 * The admin users table's "Impersonate" entry (decision
 * `inplace/docs/decisions/nc-impersonate.md`). Disabled where Nextcloud
 * refuses: oneself, and an account that never signed in. The server
 * checks both again; the hint only saves a round trip.
 */
import type { ActionMenuItem } from '$lib/components/ActionMenu.svelte';
import type { FullUser } from '$lib/api/types';
import { t } from '$lib/i18n/index.svelte';
import { AFTER_SWITCH, impersonateUser } from './impersonate';

export function impersonateAction(
	u: FullUser,
	self: boolean,
	confirm: (message: string) => Promise<boolean>,
	reportError: (e: unknown) => void
): ActionMenuItem {
	const neverLoggedIn = !u.last_login_at;
	const name = u.user.username ?? u.user.email;
	return {
		key: 'impersonate',
		label: t('inplace.impersonation.start', 'Impersonate'),
		icon: 'user',
		disabled: self || neverLoggedIn,
		hint: self
			? t('inplace.impersonation.hint_self', 'Cannot impersonate yourself')
			: neverLoggedIn
				? t(
						'inplace.impersonation.hint_never',
						'Cannot impersonate the user because it was never logged in'
					)
				: undefined,
		run: () =>
			void (async () => {
				const ok = await confirm(
					t(
						'inplace.impersonation.confirm',
						{ name },
						'Sign in as {{name}}? You act as this user until you choose “Back” in the banner.'
					)
				);
				if (!ok) return;
				try {
					await impersonateUser(u.user.id);
					window.location.assign(AFTER_SWITCH);
				} catch (e) {
					reportError(e);
				}
			})()
	};
}
