import { describe, expect, it } from 'vitest';
import { clientFormReady, validClientId } from './oauth2';

describe('validClientId', () => {
	// The id goes into a request path: a value with `/` or `..` must never
	// reach the API, or the consent page could be pointed at another route.
	it('accepts Nextcloud client ids and nothing path-like', () => {
		expect(validClientId('yqKBMl3ZaUJKr4uNvIbnEuslK0YfHAIfKclKXZ2w2Rh0fZ2NbDMqR48y7TsaofUA')).toBe(
			true
		);
		expect(validClientId('')).toBe(false);
		expect(validClientId('../admin')).toBe(false);
		expect(validClientId('a/b')).toBe(false);
	});
});

describe('clientFormReady', () => {
	// Nextcloud refuses a redirect URI with a fragment or one that is not
	// absolute; the Add button stays off for those instead of a 400.
	it('wants a name and an absolute redirect URI without a fragment', () => {
		expect(clientFormReady('App', 'https://app.example/cb')).toBe(true);
		expect(clientFormReady('App', 'com.example.app://callback')).toBe(true);
		expect(clientFormReady(' ', 'https://app.example/cb')).toBe(false);
		expect(clientFormReady('App', '/cb')).toBe(false);
		expect(clientFormReady('App', 'https://app.example/cb#x')).toBe(false);
		expect(clientFormReady('App', 'https://app.example/cb#')).toBe(false);
	});
});
