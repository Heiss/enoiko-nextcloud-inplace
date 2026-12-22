import { describe, expect, it } from 'vitest';
import {
	KINDS,
	OPERATORS,
	newCheck,
	readSpan,
	ruleReady,
	ruleZone,
	splitTags,
	writeSpan
} from './tagRules';

describe('time spans', () => {
	// The server takes Nextcloud's exact form: no space after the comma, and
	// a rule that came from Nextcloud may have its slashes escaped.
	it('are written and read as Nextcloud stores them', () => {
		const span = { from: '22:00', to: '06:00', zone: 'Europe/Berlin' };
		expect(writeSpan(span)).toBe('["22:00 Europe/Berlin","06:00 Europe/Berlin"]');
		expect(readSpan(writeSpan(span), 'UTC')).toEqual(span);
		expect(readSpan('["22:00 Europe\\/Berlin","06:00 Europe\\/Berlin"]', 'UTC')).toEqual(span);
	});

	// A browser in UTC says "UTC", which the server refused with
	// "The given time span is invalid".
	it('never carry a zone the server refuses', () => {
		expect(ruleZone('America/Argentina/Buenos_Aires')).toBe('America/Argentina/Buenos_Aires');
		expect(ruleZone('UTC')).toBe('Etc/UTC');
		expect(ruleZone('Etc/GMT+1')).toBe('Etc/UTC');
	});

	it('start as office hours in the zone of the browser', () => {
		expect(readSpan('', 'Asia/Tokyo')).toEqual({ from: '08:00', to: '17:00', zone: 'Asia/Tokyo' });
	});
});

describe('a new rule', () => {
	it('starts each condition with an operator that fits it', () => {
		for (const kind of KINDS) {
			expect(OPERATORS[kind]).toContain(newCheck(kind, 'UTC').operator);
		}
	});

	it('names a tag once, whatever its case', () => {
		expect(splitTags(' Work, work ,, Tax ')).toEqual(['Work', 'Tax']);
	});

	// The server refuses a rule without conditions or tags; the button stays
	// off instead.
	it('needs a value in every condition and a tag', () => {
		const check = { ...newCheck('FileName', 'UTC'), value: '/a/' };
		expect(ruleReady([check], 'Work')).toBe(true);
		expect(ruleReady([check], ' , ')).toBe(false);
		expect(ruleReady([], 'Work')).toBe(false);
		expect(ruleReady([check, newCheck('FileSize', 'UTC')], 'Work')).toBe(false);
	});
});
