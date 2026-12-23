import { describe, expect, it } from 'vitest';
import type { ProfileFieldDto } from '$lib/api/generated/openapi/types.gen';
import { changesOf, isSafeLink, profilePath } from './profile';

const phone: ProfileFieldDto = {
	name: 'phone',
	value: '+4915112345678',
	scope: 'v2-local',
	visibility: 'show_users_only'
};
const role: ProfileFieldDto = { name: 'role', value: '', scope: 'v2-local', visibility: 'show' };

describe('profile', () => {
	// The server stores a row for each field it is sent, so an untouched one
	// must not be: it would no longer follow Nextcloud's default.
	it('sends only what was changed', () => {
		expect(changesOf([phone, role], [phone, role])).toEqual([]);
		expect(
			changesOf(
				[phone, role],
				[
					{ ...phone, visibility: 'hide' },
					{ ...role, value: 'Baker' }
				]
			)
		).toEqual([
			{ name: 'phone', visibility: 'hide' },
			{ name: 'role', value: 'Baker' }
		]);
	});

	it('sends a field that was emptied', () => {
		expect(changesOf([phone], [{ ...phone, value: '' }])).toEqual([{ name: 'phone', value: '' }]);
	});

	it('opens no script behind a link', () => {
		expect(isSafeLink('javascript:alert(1)')).toBe(false);
		expect(isSafeLink('https://example.com')).toBe(true);
		expect(isSafeLink('tel:+4915112345678')).toBe(true);
	});

	it('keeps an uid with a space or a slash in one path part', () => {
		expect(profilePath('Anna B/c')).toBe('/u/Anna%20B%2Fc');
	});
});
