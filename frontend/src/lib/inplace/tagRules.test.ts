import { describe, expect, it } from 'vitest';
import {
	KINDS,
	OPERATORS,
	bodyOf,
	draftOf,
	newCheck,
	newDraft,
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
		const draft = { ...newDraft('UTC'), checks: [check], tags: 'Work' };
		expect(ruleReady(draft)).toBe(true);
		expect(ruleReady({ ...draft, tags: ' , ' })).toBe(false);
		expect(ruleReady({ ...draft, checks: [] })).toBe(false);
		expect(ruleReady({ ...draft, checks: [check, newCheck('FileSize', 'UTC')] })).toBe(false);
		const run = { ...draft, action: 'run' as const, tags: '', command: '/bin/scan %f' };
		expect(ruleReady(run)).toBe(true);
		expect(ruleReady({ ...run, events: [] })).toBe(false);
		expect(ruleReady({ ...run, command: ' ' })).toBe(false);
	});

	// The server takes a rule with a command as one that runs it, so a
	// command typed before switching back to tags must not be sent.
	it('sends what it does and nothing else', () => {
		const draft = { ...newDraft('UTC'), tags: 'Work', command: 'x' };
		expect(bodyOf(draft)).not.toHaveProperty('command');
		expect(bodyOf({ ...draft, action: 'run' })).not.toHaveProperty('tags');
		const rule = {
			id: 1,
			name: '',
			checks: [],
			tags: [],
			command: '/bin/scan %f',
			events: ['Written' as const],
			active: true
		};
		expect(bodyOf(draftOf(rule))).toMatchObject({ command: '/bin/scan %f', events: ['Written'] });
	});
});
