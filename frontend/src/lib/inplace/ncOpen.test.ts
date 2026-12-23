import { describe, expect, it } from 'vitest';
import { query, target } from './ncOpen';

// Nextcloud internal links (`/index.php/f/<id>`) land on `/nextcloud/open`;
// a regression here sends a migrated user's bookmarks nowhere.
describe('nextcloud web links', () => {
	it('reads only a numeric file id and the folder path', () => {
		expect(query(new URLSearchParams('fileid=42&openfile=true'))).toEqual({
			fileid: 42,
			dir: undefined
		});
		expect(query(new URLSearchParams('fileid=4x2&dir=/A'))).toEqual({
			fileid: undefined,
			dir: '/A'
		});
		expect(query(new URLSearchParams(''))).toBeNull();
	});

	it('opens a file in its folder only when the address asked for it', () => {
		const loc = { folder_id: 'f-1', file_id: 'x 2' };
		expect(target(loc, true)).toBe('/files/f-1?file=x%202');
		expect(target(loc, false)).toBe('/files/f-1');
		expect(target({ folder_id: 'f-1' }, true)).toBe('/files/f-1');
	});
});
