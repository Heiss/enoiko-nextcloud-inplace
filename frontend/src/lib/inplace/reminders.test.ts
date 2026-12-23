import { describe, expect, it } from 'vitest';
import { localInput, presets } from './reminders';

/** 2026-06-01 is a Monday. */
const offered = (day: number, hour: number) =>
	presets(new Date(2026, 5, day, hour)).map((p) => `${p.key} ${localInput(p.at)}`);

describe('presets', () => {
	// Measured in the web interface of Nextcloud 35.0.4 by setting the clock.
	it('offers what Nextcloud offers on a weekday', () => {
		expect(offered(1, 9)).toEqual([
			'later_today 2026-06-01T18:00',
			'tomorrow 2026-06-02T08:00',
			'weekend 2026-06-06T08:00',
			'next_week 2026-06-08T08:00'
		]);
	});

	it('has no "later today" from 18:00 on', () => {
		expect(offered(4, 18)[0]).toBe('tomorrow 2026-06-05T08:00');
	});

	it('leaves out the weekend from Friday and next week on Sunday', () => {
		expect(offered(5, 20)).toEqual(['tomorrow 2026-06-06T08:00', 'next_week 2026-06-08T08:00']);
		expect(offered(6, 20)).toEqual(['tomorrow 2026-06-07T08:00', 'next_week 2026-06-08T08:00']);
		expect(offered(7, 20)).toEqual(['tomorrow 2026-06-08T08:00']);
	});
});
