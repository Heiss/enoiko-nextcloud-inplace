import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { choices, makeFolders, numbered, pathBelow, upload } from './linkUploads';

vi.mock('$app/paths', () => ({ resolve: (p: string) => p, base: '/sub', assets: '' }));

interface Call {
	method: string;
	url: string;
	headers: Record<string, string>;
}

/** Answers with `status(call)`. */
function server(status: (c: Call) => number): Call[] {
	const calls: Call[] = [];
	class Xhr {
		upload: Record<string, unknown> = {};
		status = 0;
		onloadend: () => void = () => {};
		call: Call = { method: '', url: '', headers: {} };
		open(method: string, url: string) {
			this.call = { method, url, headers: {} };
		}
		setRequestHeader(name: string, value: string) {
			this.call.headers[name] = value;
		}
		send() {
			calls.push(this.call);
			this.status = status(this.call);
			queueMicrotask(() => this.onloadend());
		}
		abort() {}
	}
	vi.stubGlobal('XMLHttpRequest', Xhr);
	return calls;
}

const file = new File(['x'], 'a.txt', { type: 'text/plain', lastModified: 5000 });

describe('uploads through a link', () => {
	beforeEach(() => vi.useRealTimers());
	afterEach(() => vi.unstubAllGlobals());

	it('goes to the link, below the server’s base path, and only as a new file', async () => {
		const calls = server(() => 201);
		await upload('tok', 'a b/ü#.txt', file, undefined, ' Jörg ');
		expect(calls).toHaveLength(1);
		expect(calls[0].url).toBe('/sub/public.php/dav/files/tok/a%20b/%C3%BC%23.txt');
		expect(calls[0].headers).toMatchObject({
			'If-None-Match': '*',
			'X-Requested-With': 'XMLHttpRequest',
			'X-NC-Nickname': 'J%C3%B6rg',
			'X-OC-Mtime': '5'
		});
	});

	// A visitor must never replace what somebody else put there.
	it('takes another name when one is taken', async () => {
		const calls = server((c) => (c.url.endsWith('/a.txt') ? 412 : 201));
		await upload('tok', 'a.txt', file);
		expect(calls.map((c) => c.url)).toEqual([
			'/sub/public.php/dav/files/tok/a.txt',
			'/sub/public.php/dav/files/tok/a%20(2).txt'
		]);
	});

	it('knows a taken name from a refusal', async () => {
		const taken = server((c) => {
			if (c.method === 'HEAD') return 200;
			return c.url.endsWith('/a.txt') ? 403 : 201;
		});
		await upload('tok', 'a.txt', file);
		expect(taken.map((c) => c.method)).toEqual(['PUT', 'HEAD', 'PUT']);
		server((c) => (c.method === 'HEAD' ? 404 : 403));
		await expect(upload('tok', 'a.txt', file)).rejects.toMatchObject({ status: 403 });
	});

	it('makes each folder that is missing', async () => {
		const calls = server((c) => (c.url.endsWith('/a') ? 405 : 201));
		await makeFolders('tok', 'a/b');
		expect(calls.map((c) => c.url)).toEqual([
			'/sub/public.php/dav/files/tok/a',
			'/sub/public.php/dav/files/tok/a/b'
		]);
	});

	it('finds where a folder is below the shared one', () => {
		const chain = ['r', 'a', 'b'].map((id) => ({ id, name: id.toUpperCase() })) as never;
		expect(pathBelow('r', chain)).toBe('A/B');
	});

	it('numbers before the ending', () => {
		expect(numbered('d.x/a.txt', 2)).toBe('d.x/a (2).txt');
		expect(numbered('d.x/a', 2)).toBe('d.x/a (2)');
	});

	it('offers upload only for folders', () => {
		expect(choices('folder')).toContain('drop');
		expect(choices('file')).not.toContain('drop');
	});
});
