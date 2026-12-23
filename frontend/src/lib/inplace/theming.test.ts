import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { apiJson } from '$lib/api/client';
import { getTheming, putTheming } from '$lib/api/generated/openapi/sdk.gen';
import ThemingCard from './ThemingCard.svelte';
import { pictureUrl } from './theming';

vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	apiJson: vi.fn()
}));
vi.mock('$lib/api/generated/openapi/sdk.gen', () => ({
	getTheming: vi.fn(),
	putTheming: vi.fn(),
	deleteThemingImage: vi.fn()
}));

const state = {
	settings: { name: '', primary_color: '' },
	has_logo: false,
	has_background: false,
	revision: 4
};

describe('the theming card', () => {
	beforeEach(() => {
		vi.clearAllMocks();
		vi.mocked(getTheming).mockResolvedValue(state);
	});

	// A colour input always has a value: an untouched one must not be sent
	// as a choice, or saving a name would pin the default colour.
	it('saves only what was chosen', async () => {
		vi.mocked(putTheming).mockResolvedValue({ ...state, settings: { name: 'Our cloud' } });
		render(ThemingCard);
		await fireEvent.input(await screen.findByTestId('admin-theming-name'), {
			target: { value: 'Our cloud' }
		});
		await fireEvent.click(screen.getByTestId('admin-theming-save'));
		await screen.findByRole('status');
		expect(vi.mocked(putTheming).mock.calls[0][0].body).toEqual({
			name: 'Our cloud',
			primary_color: ''
		});
	});

	it('sends a picture as it is and shows it', async () => {
		vi.mocked(apiJson).mockResolvedValue({ ...state, has_logo: true, revision: 5 });
		const file = new File(['<svg/>'], 'logo.svg', { type: 'image/svg+xml' });
		render(ThemingCard);
		const input = await screen.findByTestId('admin-theming-logo');
		await fireEvent.change(input, { target: { files: [file] } });
		const picture = await screen.findByRole('img', { name: 'Logo' });
		expect(picture.getAttribute('src')).toBe(pictureUrl('logo', 5));
		expect(apiJson).toHaveBeenCalledWith(
			'/api/admin/nextcloud/theming/logo',
			expect.objectContaining({ method: 'PUT', body: file })
		);
	});

	it('says why something was refused and keeps what was typed', async () => {
		vi.mocked(putTheming).mockRejectedValue(new Error('The given color is invalid'));
		render(ThemingCard);
		const name = await screen.findByTestId<HTMLInputElement>('admin-theming-name');
		await fireEvent.input(name, { target: { value: 'Our cloud' } });
		await fireEvent.click(screen.getByTestId('admin-theming-save'));
		await waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
		expect(name.value).toBe('Our cloud');
	});
});
