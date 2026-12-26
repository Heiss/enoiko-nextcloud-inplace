/**
 * What the visitors of a public link may do beyond looking, and doing it
 * (inplace layer, decision
 * `inplace/docs/decisions/nc-resharing-and-link-uploads.md`). Reading goes
 * through the ordinary API; everything else through `public.php/dav`, the
 * address Nextcloud's own page uses, where the server checks each request
 * against the link.
 */
import {
	getLinkAccess,
	getPublicLinkRights,
	setLinkAccess
} from '$lib/api/generated/openapi/sdk.gen';
import type { LinkAccess, PublicLinkRightsDto } from '$lib/api/generated/openapi/types.gen';
import type { FolderAncestor } from '$lib/api/types';
import { withBase } from '$lib/utils/appPath';

export type { LinkAccess, PublicLinkRightsDto };

/** What can be chosen for a link; `custom` only comes from other apps. */
export function choices(itemType: 'file' | 'folder'): LinkAccess[] {
	return itemType === 'folder' ? ['read', 'edit', 'drop', 'request'] : ['read', 'edit'];
}

export async function accessOf(shareId: string): Promise<LinkAccess> {
	return (await getLinkAccess({ path: { id: shareId }, throwOnError: true })).access;
}

export async function setAccess(shareId: string, access: LinkAccess): Promise<void> {
	await setLinkAccess({ path: { id: shareId }, body: { access }, throwOnError: true });
}

export async function rightsOf(token: string): Promise<PublicLinkRightsDto> {
	return getPublicLinkRights({ path: { token }, throwOnError: true });
}

/** Where a folder is below the shared one, from the breadcrumb's chain. */
export function pathBelow(rootId: string, chain: FolderAncestor[]): string {
	const root = chain.findIndex((a) => a.id === rootId);
	return chain
		.slice(root + 1)
		.map((a) => a.name)
		.join('/');
}

export function join(...parts: string[]): string {
	return parts.filter(Boolean).join('/');
}

/** `name (2).ext` */
export function numbered(path: string, n: number): string {
	const slash = path.lastIndexOf('/') + 1;
	const dot = path.lastIndexOf('.');
	return dot > slash ? `${path.slice(0, dot)} (${n})${path.slice(dot)}` : `${path} (${n})`;
}

function url(token: string, path: string, below = 'files'): string {
	const segments = path.split('/').map(encodeURIComponent).join('/');
	return withBase(`/public.php/dav/${below}/${encodeURIComponent(token)}/${segments}`);
}

export class LinkError extends Error {
	constructor(readonly status: number) {
		super(`HTTP ${status}`);
	}
}

interface Sending {
	headers?: Record<string, string>;
	body?: Blob;
	onprogress?: (fraction: number) => void;
}

/** Give up on a server that takes nothing for this long. */
const STALL_MS = 60_000;

/** XHR, because `fetch` does not say how far an upload is. */
function send(method: string, to: string, { headers, body, onprogress }: Sending): Promise<number> {
	return new Promise((resolve, reject) => {
		// Not the API: no session to refresh, and the body is the file itself.
		// eslint-disable-next-line no-restricted-globals
		const xhr = new XMLHttpRequest();
		xhr.open(method, to);
		// Lets the page's password cookie count.
		xhr.setRequestHeader('X-Requested-With', 'XMLHttpRequest');
		for (const [name, value] of Object.entries(headers ?? {})) xhr.setRequestHeader(name, value);
		let stalled: ReturnType<typeof setTimeout>;
		const wait = () => {
			clearTimeout(stalled);
			stalled = setTimeout(() => xhr.abort(), STALL_MS);
		};
		xhr.upload.onprogress = (e) => {
			wait();
			if (e.lengthComputable && e.total > 0) onprogress?.(e.loaded / e.total);
		};
		// The server may need its time to store what it has.
		xhr.upload.onload = () => clearTimeout(stalled);
		xhr.onloadend = () => {
			clearTimeout(stalled);
			if (xhr.status >= 200 && xhr.status < 300) resolve(xhr.status);
			else reject(new LinkError(xhr.status));
		};
		if (body) wait();
		xhr.send(body ?? null);
	});
}

async function run(method: string, to: string, sending: Sending = {}): Promise<number> {
	try {
		return await send(method, to, sending);
	} catch (e) {
		if (e instanceof LinkError) return e.status;
		throw e;
	}
}

/** Nextcloud numbers no more. */
const PARTS = 10_000;

/** How much the server takes at once, asked for once per link. */
const partSizes = new Map<string, number>();

async function partSize(token: string): Promise<number> {
	let size = partSizes.get(token);
	if (!size) {
		size = (await rightsOf(token)).part_size;
		partSizes.set(token, size);
	}
	return size;
}

/** Waits before a part is sent again: a mobile network comes back. */
const AGAIN_MS = [1_000, 5_000, 15_000];

async function sendPart(to: string, body: Blob, onprogress: (fraction: number) => void) {
	for (let n = 0; ; n++) {
		const status = await run('PUT', to, { body, onprogress });
		if (status >= 200 && status < 300) return;
		// 0: no answer. What the server refuses, it refuses again.
		if ((status !== 0 && status < 500) || status === 507 || n === AGAIN_MS.length)
			throw new LinkError(status);
		await new Promise((resolve) => setTimeout(resolve, AGAIN_MS[n]));
	}
}

/** Upload `file` in parts and hand them to `finish`, given their address. */
async function inParts(
	token: string,
	file: File,
	least: number,
	onprogress: ((fraction: number) => void) | undefined,
	finish: (parts: string) => Promise<void>
): Promise<void> {
	const name = `web-file-upload-${crypto.getRandomValues(new Uint32Array(4)).join('-')}`;
	const to = (part = '') => url(token, name + part, 'uploads');
	await send('MKCOL', to(), {});
	try {
		const size = Math.max(least, Math.ceil(file.size / PARTS));
		for (let at = 0, n = 1; at < file.size; at += size, n++) {
			const part = file.slice(at, at + size);
			await sendPart(to(`/${n}`), part, (f) => onprogress?.((at + f * part.size) / file.size));
		}
		await finish(to('/.file'));
	} catch (e) {
		await run('DELETE', to());
		throw e;
	}
}

/**
 * Upload `file` to `path` below the link. A name that is taken gets a
 * number: a visitor's upload never replaces what is there.
 */
export async function upload(
	token: string,
	path: string,
	file: File,
	onprogress?: (fraction: number) => void,
	nickname = ''
): Promise<void> {
	const headers: Record<string, string> = {
		'If-None-Match': '*',
		'Content-Type': file.type || 'application/octet-stream',
		'X-OC-Mtime': String(Math.floor(file.lastModified / 1000))
	};
	if (nickname.trim()) headers['X-NC-Nickname'] = encodeURIComponent(nickname.trim());
	const place = async (put: (to: string) => Promise<number>) => {
		for (let n = 1; n < 100; n++) {
			const to = n === 1 ? path : numbered(path, n);
			const status = await put(url(token, to));
			if (status === 201 || status === 204) return;
			// 403 is the answer where the link may not change what is there.
			const taken = status === 412 || (status === 403 && (await exists(token, to)));
			if (!taken) throw new LinkError(status);
		}
		throw new LinkError(412);
	};
	const part = await partSize(token);
	if (file.size <= part) return place((to) => run('PUT', to, { headers, body: file, onprogress }));
	const { 'X-OC-Mtime': mtime, 'X-NC-Nickname': who } = headers;
	const end = {
		'X-OC-Mtime': mtime,
		...(who && { 'X-NC-Nickname': who }),
		'OC-Total-Length': String(file.size),
		Overwrite: 'F'
	};
	return inParts(token, file, part, onprogress, (parts) =>
		place((to) => run('MOVE', parts, { headers: { ...end, Destination: to } }))
	);
}

async function exists(token: string, path: string): Promise<boolean> {
	return (await run('HEAD', url(token, path))) === 200;
}

/** Make `path` and what is missing above it. */
export async function makeFolders(token: string, path: string): Promise<void> {
	const names = path.split('/').filter(Boolean);
	for (let i = 1; i <= names.length; i++) {
		const status = await run('MKCOL', url(token, names.slice(0, i).join('/')));
		// 405: it is there.
		if (status !== 201 && status !== 405) throw new LinkError(status);
	}
}

export async function makeFolder(token: string, path: string): Promise<void> {
	await send('MKCOL', url(token, path), {});
}

export async function remove(token: string, path: string): Promise<void> {
	await send('DELETE', url(token, path), {});
}

export async function rename(token: string, from: string, to: string): Promise<void> {
	const headers = { Destination: url(token, to), Overwrite: 'F' };
	await send('MOVE', url(token, from), { headers });
}
