import { describe, expect, it } from 'vitest';
import { limitFrom } from './downloadLimit';

describe('limitFrom', () => {
	// `0` and a typing error must not remove the limit: a link meant for one
	// download would be open to everyone.
	it('takes a number from 1, nothing for no limit, and refuses the rest', () => {
		expect(limitFrom(' 5 ')).toBe(5);
		expect(limitFrom('')).toBeNull();
		for (const typed of ['0', '-1', '2.5', 'five', '4294967296'])
			expect(limitFrom(typed)).toBeUndefined();
	});
});
