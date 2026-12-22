/**
 * Login page, second factor (inplace layer, decision nc-totp.md).
 *
 * Regression it would catch: the page treated every 401 as "incorrect
 * username or password", so an account with TOTP could never sign in from
 * the browser — the server's `TotpRequired` answer looked like a typo.
 * Pinned here, at the page, because the branch is the page's.
 */
import { it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

const { goto, pageState, session } = vi.hoisted(() => {
	const store: { user: unknown; setUser: (u: unknown) => void } = {
		user: null,
		setUser(u) {
			store.user = u;
		}
	};
	return {
		goto: vi.fn(),
		pageState: { url: new URL('http://localhost/login') } as { url: URL },
		session: store
	};
});
vi.mock('$app/navigation', () => ({ goto }));
vi.mock('$app/state', () => ({ page: pageState }));
vi.mock('$lib/stores/session.svelte', () => ({ session }));
vi.mock('$lib/auth/logout', () => ({
	clearLocalSession: vi.fn().mockResolvedValue({}),
	performLogout: vi.fn()
}));
vi.mock('$lib/api/endpoints/auth', () => ({
	bindDpopIfPossible: vi.fn().mockResolvedValue(false),
	exchangeOidcCode: vi.fn(),
	fetchMe: vi.fn(),
	login: vi.fn(),
	register: vi.fn(),
	sendMagicLink: vi.fn(),
	setupAdmin: vi.fn()
}));

import * as auth from '$lib/api/endpoints/auth';
import { ApiError } from '$lib/api/client';
import { serverConfig } from '$lib/stores/serverConfig.svelte';
import LoginPage from '../../routes/login/+page.svelte';

const login = auth.login as unknown as ReturnType<typeof vi.fn>;

function rejection(errorType: string): ApiError {
	return new ApiError(401, 'Unauthorized', '/api/auth/login', errorType, errorType);
}

beforeEach(() => {
	vi.clearAllMocks();
	session.user = null;
	(auth.fetchMe as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(null);
	serverConfig.initialized = true;
	serverConfig.auth = {
		...serverConfig.auth,
		password: { enabled: true },
		magic_link: { enabled: false },
		registration: { enabled: false }
	};
});

async function submit(): Promise<void> {
	await fireEvent.click(screen.getByTestId('login-submit-btn'));
}

it('asks for the code after TotpRequired and sends it with the password', async () => {
	login.mockRejectedValueOnce(rejection('TotpRequired'));
	login.mockResolvedValueOnce({ user: { id: '1' } });
	render(LoginPage);
	await screen.findByTestId('login-form');
	await fireEvent.input(screen.getByTestId('login-username-input'), { target: { value: 'alice' } });
	await fireEvent.input(screen.getByTestId('login-password-input'), { target: { value: 'pw' } });
	expect(screen.queryByTestId('login-totp-input')).toBeNull();

	await submit();
	const field = await screen.findByTestId('login-totp-input');
	// Not shown as a wrong password.
	expect(screen.queryByText(/Incorrect username or password/)).toBeNull();

	await fireEvent.input(field, { target: { value: '123456' } });
	await submit();
	await waitFor(() => expect(login).toHaveBeenLastCalledWith('alice', 'pw', '123456'));
});

it('says the code was wrong on TotpInvalid and keeps the field', async () => {
	login.mockRejectedValueOnce(rejection('TotpRequired'));
	login.mockRejectedValueOnce(rejection('TotpInvalid'));
	render(LoginPage);
	await screen.findByTestId('login-form');
	await fireEvent.input(screen.getByTestId('login-username-input'), { target: { value: 'alice' } });
	await fireEvent.input(screen.getByTestId('login-password-input'), { target: { value: 'pw' } });
	await submit();
	await fireEvent.input(await screen.findByTestId('login-totp-input'), {
		target: { value: '000000' }
	});
	await submit();
	await screen.findByText(/That code did not work/);
	expect(screen.getByTestId('login-totp-input')).toBeTruthy();
});
