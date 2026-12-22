import { describe, expect, it } from 'vitest';
import { validClientId } from './oauth2';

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
