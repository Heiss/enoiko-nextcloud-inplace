/**
 * Rules that tag files on their own (inplace layer, decision
 * `inplace/docs/decisions/nc-flow.md`): an administrator's, which count for
 * everyone, and a user's own.
 */
import {
	createOwnTagRule,
	createTagRule,
	deleteOwnTagRule,
	deleteTagRule,
	listOwnTagRules,
	listTagRules,
	updateOwnTagRule,
	updateTagRule
} from '$lib/api/generated/openapi/sdk.gen';
import type {
	SaveTagRuleDto,
	TagRuleCheckDto,
	TagRuleCheckKind,
	TagRuleDto,
	TagRuleEvent,
	TagRulesDto
} from '$lib/api/generated/openapi/types.gen';

/** Whose rules a card shows. */
export type RuleScope = 'everyone' | 'own';

export async function loadTagRules(scope: RuleScope): Promise<TagRulesDto> {
	return scope === 'own'
		? listOwnTagRules({ throwOnError: true })
		: listTagRules({ throwOnError: true });
}

/** Save a new rule (`id` null) or an existing one. */
export async function saveTagRule(
	scope: RuleScope,
	id: number | null,
	body: SaveTagRuleDto
): Promise<void> {
	if (id === null) {
		const create = scope === 'own' ? createOwnTagRule : createTagRule;
		await create({ body, throwOnError: true });
	} else {
		const update = scope === 'own' ? updateOwnTagRule : updateTagRule;
		await update({ path: { id }, body, throwOnError: true });
	}
}

export async function removeTagRule(scope: RuleScope, id: number): Promise<void> {
	const remove = scope === 'own' ? deleteOwnTagRule : deleteTagRule;
	await remove({ path: { id }, throwOnError: true });
}

const TEXT = ['is', '!is', 'matches', '!matches'];

/** What can be asked of each property, the usual question first. */
export const OPERATORS: Record<TagRuleCheckKind, string[]> = {
	FileName: ['matches', '!matches', 'is', '!is'],
	FileMimeType: TEXT,
	FileSize: ['greater', 'less', '!greater', '!less'],
	FileSystemTags: ['is', '!is'],
	UserGroupMembership: ['is', '!is'],
	RequestUserAgent: TEXT,
	RequestTime: ['in', '!in'],
	RequestRemoteAddress: ['matchesIPv4', '!matchesIPv4', 'matchesIPv6', '!matchesIPv6'],
	RequestURL: TEXT
};

export const KINDS = Object.keys(OPERATORS) as TagRuleCheckKind[];

/** An example in the empty field. */
export function example(check: TagRuleCheckDto): string {
	const pattern = check.operator.endsWith('matches');
	switch (check.kind) {
		case 'FileName':
			return pattern ? '/^invoice.*\\.pdf$/i' : 'invoice.pdf';
		case 'FileMimeType':
			return pattern ? '/^image\\//' : 'application/pdf';
		case 'FileSize':
			return '5 MB';
		case 'RequestRemoteAddress':
			return check.operator.endsWith('v6') ? '2001:db8::/32' : '192.168.0.0/16';
		case 'RequestURL':
			return pattern ? '/\\/remote\\.php\\//' : 'webdav';
		case 'RequestUserAgent':
			return pattern ? '/Android/' : 'android';
		default:
			return '';
	}
}

/** Values Nextcloud knows by name. */
export const NAMED: Partial<Record<TagRuleCheckKind, string[]>> = {
	RequestUserAgent: ['android', 'ios', 'desktop', 'mail'],
	RequestURL: ['webdav']
};

/** A time span as Nextcloud stores it: `["08:00 Europe/Berlin","17:00 Europe/Berlin"]`. */
export interface Span {
	from: string;
	to: string;
	zone: string;
}

/** The browser's time zone, if it is one Nextcloud takes: `Area/Place`. */
export function ruleZone(zone = Intl.DateTimeFormat().resolvedOptions().timeZone): string {
	return /^[A-Za-z_-]+(\/[A-Za-z_-]+)+$/.test(zone) ? zone : 'Etc/UTC';
}

export function readSpan(value: string, zone: string): Span {
	const m = /^\["(\d\d:\d\d) ([^" ]+)","(\d\d:\d\d) [^" ]+"\]$/.exec(value.replaceAll('\\/', '/'));
	return m ? { from: m[1], to: m[3], zone: m[2] } : { from: '08:00', to: '17:00', zone };
}

export function writeSpan(s: Span): string {
	return JSON.stringify([`${s.from} ${s.zone}`, `${s.to} ${s.zone}`]);
}

export function newCheck(kind: TagRuleCheckKind, zone: string): TagRuleCheckDto {
	const value = kind === 'RequestTime' ? writeSpan(readSpan('', zone)) : '';
	return { kind, operator: OPERATORS[kind][0], value };
}

/** Tag names from a comma-separated field, each once. */
export function splitTags(text: string): string[] {
	const names = text
		.split(',')
		.map((n) => n.trim())
		.filter(Boolean);
	return names.filter((n, i) => names.findIndex((m) => m.toLowerCase() === n.toLowerCase()) === i);
}

/** What a command can wait for. */
export const EVENTS: TagRuleEvent[] = [
	'Created',
	'Written',
	'Renamed',
	'Copied',
	'Deleted',
	'Tagged'
];

/** A rule in the form. It sets tags, or it runs a command after some events. */
export interface Draft {
	/** Null for a new rule. */
	id: number | null;
	name: string;
	checks: TagRuleCheckDto[];
	action: 'tag' | 'run';
	tags: string;
	command: string;
	events: TagRuleEvent[];
}

export function draftOf(rule: TagRuleDto): Draft {
	return {
		id: rule.id,
		name: rule.name,
		checks: rule.checks.map((c) => ({ ...c })),
		action: rule.command == null ? 'tag' : 'run',
		tags: rule.tags.join(', '),
		command: rule.command ?? '',
		events: rule.events
	};
}

export function newDraft(zone: string): Draft {
	return {
		id: null,
		name: '',
		checks: [newCheck('FileName', zone)],
		action: 'tag',
		tags: '',
		command: '',
		events: ['Created']
	};
}

export function bodyOf(draft: Draft): SaveTagRuleDto {
	const { name, checks } = draft;
	return draft.action === 'run'
		? { name, checks, command: draft.command, events: draft.events }
		: { name, checks, tags: splitTags(draft.tags) };
}

/** Ready to save: every condition has a value and there is something to do. */
export function ruleReady(draft: Draft): boolean {
	const { checks, action } = draft;
	const acts =
		action === 'run'
			? draft.command.trim() !== '' && draft.events.length > 0
			: splitTags(draft.tags).length > 0;
	return checks.length > 0 && checks.every((c) => c.value.trim()) && acts;
}
