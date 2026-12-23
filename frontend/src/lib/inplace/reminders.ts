/**
 * Reminders on files and folders, the ones the Nextcloud apps set too
 * (inplace layer, decision `inplace/docs/decisions/nc-reminders-web.md`).
 */
import {
	deleteFileReminder,
	getFileReminder,
	setFileReminder
} from '$lib/api/generated/openapi/sdk.gen';

export type ReminderKind = 'file' | 'folder';
export type PresetKey = 'later_today' | 'tomorrow' | 'weekend' | 'next_week';

export interface Preset {
	key: PresetKey;
	at: Date;
}

/** `days` from now at `hour` o'clock, by the reader's clock. */
function on(now: Date, days: number, hour: number): Date {
	return new Date(now.getFullYear(), now.getMonth(), now.getDate() + days, hour);
}

/**
 * What Nextcloud offers at that moment: later today (18:00) until then,
 * tomorrow, Saturday from Monday to Thursday, and Monday except on a Sunday,
 * when that is tomorrow; all at 8:00.
 */
export function presets(now: Date): Preset[] {
	const day = now.getDay();
	const all: Preset[] = [];
	if (now.getHours() < 18) all.push({ key: 'later_today', at: on(now, 0, 18) });
	all.push({ key: 'tomorrow', at: on(now, 1, 8) });
	if (day >= 1 && day <= 4) all.push({ key: 'weekend', at: on(now, 6 - day, 8) });
	if (day !== 0) all.push({ key: 'next_week', at: on(now, 8 - day, 8) });
	return all;
}

/** For `<input type="datetime-local">`, which knows no time zone. */
export function localInput(at: Date): string {
	const two = (n: number) => String(n).padStart(2, '0');
	return (
		`${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}` +
		`T${two(at.getHours())}:${two(at.getMinutes())}`
	);
}

export async function reminderOf(kind: ReminderKind, id: string): Promise<Date | null> {
	const { due_at } = await getFileReminder({ path: { kind, id }, throwOnError: true });
	return due_at ? new Date(due_at) : null;
}

export async function remind(kind: ReminderKind, id: string, at: Date): Promise<void> {
	await setFileReminder({
		path: { kind, id },
		body: { due_at: at.toISOString() },
		throwOnError: true
	});
}

export async function clearReminder(kind: ReminderKind, id: string): Promise<void> {
	await deleteFileReminder({ path: { kind, id }, throwOnError: true });
}
