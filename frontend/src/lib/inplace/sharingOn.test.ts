import { beforeEach, expect, it, vi } from 'vitest';
import { sharingOn } from './sharingOn.svelte';

const api = vi.hoisted(() => ({ getSharing: vi.fn(), setMayShare: vi.fn(), all: vi.fn() }));
vi.mock('$lib/api/generated/openapi/sdk.gen', () => api);
vi.mock('$lib/api/endpoints/grants', () => ({ fetchGrantsForResource: api.all }));

beforeEach(() => {
	vi.clearAllMocks();
	api.setMayShare.mockResolvedValue({});
});

const answer = (over: object) =>
	api.getSharing.mockResolvedValue({
		manages: false,
		roles: ['viewer'],
		grants: [],
		may_share: [],
		...over
	});

it('offers a recipient only what they may give', async () => {
	answer({});
	const sharing = sharingOn();
	await sharing.load('folder', 'f');
	expect(sharing.allowed).toBe(true);
	expect([sharing.offers('viewer'), sharing.offers('editor')]).toEqual([true, false]);
	expect(sharing.reaches({ type: 'email', id: 'a@b.c', label: '' })).toBe(false);
	answer({ roles: [] });
	await sharing.load('folder', 'f');
	expect(sharing.allowed).toBe(false);
});

// As Nextcloud's dialog, measured: 31 for "Allow editing", 1 for "View only".
it('lets editors share on, and not who may only look', async () => {
	answer({ manages: true, roles: ['viewer', 'editor', 'owner'], may_share: ['old'] });
	const sharing = sharingOn();
	await sharing.load('file', 'f');
	await sharing.given(['new'], 'editor');
	await sharing.given(['old'], 'viewer');
	await sharing.given(['boss'], 'owner');
	expect(api.setMayShare.mock.calls.map(([c]) => [c.path.grant, c.body.may_share])).toEqual([
		['new', true],
		['old', false]
	]);
	expect([sharing.on('new'), sharing.on('old')]).toEqual([true, false]);
});

it('stays out of the way for drives', async () => {
	api.all.mockResolvedValue([]);
	const sharing = sharingOn();
	await sharing.load('drive', 'd');
	await sharing.given(['g'], 'editor');
	expect(api.getSharing).not.toHaveBeenCalled();
	expect(api.setMayShare).not.toHaveBeenCalled();
	expect(sharing.switchable('viewer')).toBe(false);
});
