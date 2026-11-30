// UI translations. English is the source and the fallback; other locales may leave keys out.
import { en, type MessageKey, type Messages } from './locales/en';
import tr from './locales/tr';
import ru from './locales/ru';
import de from './locales/de';
import es from './locales/es';
import fr from './locales/fr';
import ptBR from './locales/pt-BR';

export type { MessageKey, Messages };

export const LANGS = ['en', 'tr', 'ru', 'de', 'es', 'fr', 'pt-BR'] as const;
export type Lang = (typeof LANGS)[number];

/** Each language written in itself (shown in the language picker). */
export const LANGUAGE_NAMES: Record<Lang, string> = {
  en: 'English', tr: 'Türkçe', ru: 'Русский', de: 'Deutsch', es: 'Español', fr: 'Français', 'pt-BR': 'Português (Brasil)',
};

const BCP47: Record<Lang, string> = { en: 'en-US', tr: 'tr-TR', ru: 'ru-RU', de: 'de-DE', es: 'es-ES', fr: 'fr-FR', 'pt-BR': 'pt-BR' };

const dicts: Record<Lang, Partial<Messages>> = { en, tr, ru, de, es, fr, 'pt-BR': ptBR };

let current: Lang = 'en';
export function setLang(l: Lang) { current = l; }
export function lang(): Lang { return current; }
/** BCP-47 tag for Intl / toLocaleString. */
export function locale(): string { return BCP47[current]; }

/** Picks a supported language from browser language tags (used when the app cannot tell us). */
export function resolveLang(tags: readonly string[]): Lang {
  for (const tag of tags) {
    const primary = tag.toLowerCase().split('-')[0];
    if (primary === 'pt') return 'pt-BR';
    if (primary === 'tr' || primary === 'ru' || primary === 'de' || primary === 'es' || primary === 'fr') return primary;
    if (primary === 'en') return 'en';
  }
  return 'en';
}

type Params = Record<string, string | number>;
function fill(text: string, params?: Params): string {
  return params ? text.replace(/\{(\w+)\}/g, (m, k: string) => (k in params ? String(params[k]) : m)) : text;
}

export function t(key: MessageKey, params?: Params): string {
  return fill(dicts[current][key] ?? en[key] ?? key, params);
}

/** Base names of keys that have `.one` / `.other` (and, for some languages, `.few` / `.many`) forms. */
export type PluralKey<K = MessageKey> = K extends `${infer B}.other` ? B : never;

/** Plural-aware lookup: picks `${key}.${rule}` for the current language, else its `.other`, else English. `{n}` is filled in. */
export function tp(key: PluralKey, n: number, params?: Params): string {
  const rule = new Intl.PluralRules(locale()).select(n);
  const mine = dicts[current] as Record<string, string | undefined>;
  const eng = en as Record<string, string>;
  const text = mine[`${key}.${rule}`] ?? mine[`${key}.other`] ?? eng[`${key}.${rule}`] ?? eng[`${key}.other`] ?? key;
  return fill(text, { n, ...params });
}
