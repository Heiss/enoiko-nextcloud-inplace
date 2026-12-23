import { render, screen } from '@testing-library/svelte';
import { describe, expect, it } from 'vitest';
import type { Notification } from '$lib/api/types';
import NotificationRow from './NotificationRow.svelte';

function reminder(payload: Record<string, unknown>): Notification {
	return {
		id: 'n1',
		kind: 'file_reminder',
		payload,
		created_at: '2026-01-01T00:00:00Z',
		read_at: null
	} as Notification;
}

// Without its own branch a due file reminder read "Notification
// (file_reminder)." and led nowhere.
describe('NotificationRow: file reminders', () => {
	it('names the file and leads to its folder', () => {
		const row = reminder({
			resource_type: 'file',
			resource_id: 'f1',
			resource_name: 'tax.pdf',
			navigate_folder_id: 'd1'
		});
		render(NotificationRow, { row });
		expect(screen.getByRole('link', { name: 'tax.pdf' }).getAttribute('href')).toBe(
			'/files/d1?file=f1'
		);
	});

	it('leads to a folder itself', () => {
		const row = reminder({
			resource_type: 'folder',
			resource_id: 'd2',
			resource_name: 'Taxes',
			navigate_folder_id: 'd2'
		});
		render(NotificationRow, { row });
		expect(screen.getByRole('link', { name: 'Taxes' }).getAttribute('href')).toBe('/files/d2');
	});
});

// Without its own branch the bell read "Notification (nc_suspicious_login)."
// and never named the address the sign-in came from.
describe('NotificationRow: suspicious logins', () => {
	it('names the address', () => {
		const row = {
			...reminder({ ip: '203.0.113.9' }),
			kind: 'nc_suspicious_login'
		} as Notification;
		render(NotificationRow, { row });
		expect(screen.getByText(/New login detected from 203\.0\.113\.9/)).toBeTruthy();
	});
});
