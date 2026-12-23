/**
 * The layer's own strings, one file per locale. Apart from upstream's
 * `static/locales`, where every update of Enoiko adds keys, too.
 *
 * The files are flat (`"reminders.set": "…"`): `t()` looks a whole key up
 * before it splits it at the dots, so they are laid over upstream's nested
 * dictionary as they are.
 */
const files = import.meta.glob<Record<string, string>>('./locales/*.json', { import: 'default' });

/** Never fails: without them upstream's strings must still be there. */
export async function layerStrings(locale: string): Promise<Record<string, string>> {
	try {
		return (await files[`./locales/${locale}.json`]?.()) ?? {};
	} catch (err) {
		console.error('i18n: failed to load the strings of the layer', locale, err);
		return {};
	}
}
