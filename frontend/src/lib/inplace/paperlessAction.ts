/**
 * "Send to Paperless" in the files context menu (decision
 * `inplace/docs/decisions/nc-paperless.md`). Offered for files only, and
 * only once the account set address and token, as on Nextcloud.
 */
import type { ContextMenuEntry } from '$lib/components/ContextMenu.svelte';
import { t } from '$lib/i18n/index.svelte';
import { ui } from '$lib/stores/ui.svelte';
import { errorToast } from '$lib/utils/errors';
import { paperless, sendToPaperless } from './paperless.svelte';

export function paperlessEntry(fileId: string, close: () => void): ContextMenuEntry | null {
	paperless.ensure();
	if (!paperless.configured) return null;
	return {
		key: 'paperless',
		label: t('inplace.paperless.send', 'Send to Paperless'),
		icon: 'paper-plane',
		testid: 'files-ctx-paperless-item',
		onselect: () => {
			close();
			sendToPaperless(fileId)
				.then(() => ui.notify(t('inplace.paperless.sent', 'Sent to Paperless'), 'success'))
				.catch(errorToast);
		}
	};
}
