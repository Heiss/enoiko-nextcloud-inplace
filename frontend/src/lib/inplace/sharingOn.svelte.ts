/**
 * Sharing on, for the share dialog (inplace layer, decision
 * `inplace/docs/decisions/nc-resharing-and-link-uploads.md`): what somebody
 * may hand out of an item, and which recipients may hand it on.
 */
import { getSharing, setMayShare } from '$lib/api/generated/openapi/sdk.gen';
import {
	fetchGrantsForResource,
	type Grant,
	type GrantTargetType,
	type ShareRole
} from '$lib/api/endpoints/grants';
import type { Recipient } from '$lib/api/endpoints/recipients';

const ALL: ShareRole[] = ['viewer', 'editor', 'owner'];

export function sharingOn() {
	let manages = $state(true);
	let roles = $state<ShareRole[]>(ALL);
	let mayShare = $state<string[]>([]);
	/** Only files and folders are shared on. */
	let has = $state(false);

	async function set(grant: string, on: boolean) {
		await setMayShare({ path: { grant }, body: { may_share: on }, throwOnError: true });
		mayShare = on ? [...mayShare, grant] : mayShare.filter((id) => id !== grant);
	}

	return {
		/** Whether the caller manages all shares of the item, not only theirs. */
		get manages() {
			return manages;
		},
		/** Whether they may share it at all. */
		get allowed() {
			return roles.length > 0;
		},
		offers: (role: ShareRole) => roles.includes(role),
		/** An invitation makes an account, which is the owner's to decide. */
		reaches: (r: Recipient) => manages || r.type !== 'email',
		/** In place of upstream's list, which only an owner gets. */
		async load(kind: GrantTargetType, id: string): Promise<Grant[]> {
			has = false;
			if (kind === 'file' || kind === 'folder') {
				try {
					const s = await getSharing({ path: { kind, id }, throwOnError: true });
					manages = s.manages;
					roles = ALL.filter((r) => s.roles.includes(r));
					mayShare = s.may_share;
					has = true;
					return s.grants as Grant[];
				} catch {
					/* As without the layer; upstream says what is wrong. */
				}
			}
			manages = true;
			roles = ALL;
			mayShare = [];
			return fetchGrantsForResource(kind, id);
		},
		/** Whether to offer the switch: an owner may share anyway. */
		switchable: (role: ShareRole) => has && role !== 'owner',
		on: (grant: string) => mayShare.includes(grant),
		set,
		/**
		 * After a role was given: Nextcloud's dialog lets those share on who may
		 * edit, and not those who may only look.
		 */
		async given(grants: string[] | undefined, role: ShareRole) {
			if (!has || role === 'owner') return;
			for (const id of grants ?? []) await set(id, role === 'editor');
		}
	};
}

export type SharingOn = ReturnType<typeof sharingOn>;
