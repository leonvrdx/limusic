// Personal fork: pt-BR lyric translation through DeepSeek, driven ONLY by the explicit click on the
// lyrics footer's translate button. No code path in this module calls the translation API on app
// start, track change, lyrics load, source change or cache restore.
//
// State is per song and in memory. Every track change turns translation off; a new lyric version
// (source or text change) also drops the shown translation. Toggling off keeps the result in memory
// so toggling on again shows it without another call. The mini player window, which has no footer,
// mirrors what the main view chose through the backend's in-memory display, never calling the API.
import { browser } from '$app/environment';
import { getCurrentWindow } from '@tauri-apps/api/window';
import * as api from './api';
import { playback } from './player.svelte';

// The mini player window only mirrors; it never resets or changes the main window's choice.
const isMiniWindow = browser && getCurrentWindow().label === 'mini';

export type LyricTranslationStatus = 'off' | 'loading' | 'on' | 'error';

export interface CurrentLyricTranslation {
	videoId: string;
	lyricsKey: string;
	status: LyricTranslationStatus;
	origin: api.LyricTranslationOrigin | null;
	fingerprint: string;
	translations: Record<number, string>;
	hasResult: boolean;
	error: string;
}

export const lyricTranslation = $state<CurrentLyricTranslation>({
	videoId: '',
	lyricsKey: '',
	status: 'off',
	origin: null,
	fingerprint: '',
	translations: {},
	hasResult: false,
	error: ''
});

export interface LyricTranslationMirror {
	videoId: string;
	lyricsKey: string;
	translations: Record<number, string>;
}

/** Mini-player window: read-only copy of what the main view is showing. */
export const lyricTranslationMirror = $state<LyricTranslationMirror>({
	videoId: '',
	lyricsKey: '',
	translations: {}
});

let generation = 0;
let mirrorToken = 0;

/** Signature of the exact lines a translation belongs to: text and singer of every line. */
export function lyricsKey(lyrics: api.Lyrics | null | undefined): string {
	if (!lyrics) return '';
	return JSON.stringify(lyrics.lines.map((l) => [l.text, l.agent ?? '']));
}

/** Only what the backend needs: text, singer and (for the no-key fallback) source translation.
 *  Timing, words and everything else stay untouched in the webview. */
export function toTranslationLines(lyrics: api.Lyrics): api.LyricTranslationLine[] {
	return lyrics.lines.map((l) => ({
		text: l.text,
		...(l.agent ? { agent: l.agent } : {}),
		...(l.translation ? { translation: l.translation } : {})
	}));
}

function itemsFrom(translations: Record<number, string>): api.LyricTranslationItem[] {
	return Object.entries(translations)
		.map(([i, text]) => ({ i: Number(i), text }))
		.sort((a, b) => a.i - b.i);
}

function errorText(e: unknown): string {
	if (typeof e === 'string' && e.trim()) return e;
	if (e && typeof e === 'object' && typeof (e as { message?: unknown }).message === 'string') {
		const message = (e as { message: string }).message;
		if (message.trim()) return message;
	}
	return 'Não foi possível traduzir a letra. Tente novamente.';
}

function setOff(videoId: string) {
	generation++;
	lyricTranslation.videoId = videoId;
	lyricTranslation.lyricsKey = '';
	lyricTranslation.status = 'off';
	lyricTranslation.origin = null;
	lyricTranslation.fingerprint = '';
	lyricTranslation.translations = {};
	lyricTranslation.hasResult = false;
	lyricTranslation.error = '';
}

/** Song change: always off, and tell the mini player to hide what it was mirroring. */
export function resetForSongChange() {
	setOff(playback.now?.videoId ?? '');
	api.resetLyricTranslationDisplay().catch(() => {});
}

/** Lyrics of the current song loaded or changed. Same song + same lines keeps the state; a new
 *  song or a changed lyric version starts off and clears the mini player mirror. */
export function prepareTranslation(videoId: string, key: string) {
	if (!videoId || !key) return;
	if (lyricTranslation.videoId === videoId && lyricTranslation.lyricsKey === key) return;
	const shouldReset =
		lyricTranslation.videoId !== videoId ||
		lyricTranslation.lyricsKey !== '' ||
		lyricTranslation.status !== 'off' ||
		lyricTranslation.hasResult;
	setOff(videoId);
	lyricTranslation.lyricsKey = key;
	if (shouldReset) api.resetLyricTranslationDisplay().catch(() => {});
}

/** The user picked another lyric source for this song: old translation no longer applies. */
export function resetAfterLyricsChange(videoId: string) {
	setOff(videoId);
	api.resetLyricTranslationDisplay().catch(() => {});
}

/** Footer button click. The only function in the UI that may reach `translate_lyrics`. */
export async function toggleLyricTranslation(track: api.LyricsTrack, lyrics: api.Lyrics) {
	const key = lyricsKey(lyrics);
	if (!key || !lyrics.lines.some((l) => l.text.trim() !== '')) return;
	prepareTranslation(track.videoId, key);
	if (lyricTranslation.videoId !== track.videoId || lyricTranslation.lyricsKey !== key) return;
	// A second click while the request is in flight must not start another one.
	if (lyricTranslation.status === 'loading') return;
	if (lyricTranslation.status === 'on') {
		lyricTranslation.status = 'off';
		api.hideLyricTranslation(track.videoId, lyricTranslation.fingerprint).catch(() => {});
		return;
	}
	if (lyricTranslation.hasResult) {
		// Already translated for this exact lyric: show it again without calling the API.
		lyricTranslation.status = 'on';
		lyricTranslation.error = '';
		api.showLyricTranslation({
			videoId: track.videoId,
			fingerprint: lyricTranslation.fingerprint,
			origin: lyricTranslation.origin ?? 'ai',
			translations: itemsFrom(lyricTranslation.translations)
		}).catch(() => {});
		return;
	}
	const token = ++generation;
	lyricTranslation.status = 'loading';
	lyricTranslation.error = '';
	try {
		const result = await api.translateLyrics({
			videoId: track.videoId,
			title: track.title,
			artists: track.artists,
			album: track.album,
			lines: toTranslationLines(lyrics)
		});
		// The song or its lyrics changed while the request was in flight. The backend may have cached
		// the answer for the old song, but it must not turn translation on (or show an error) here.
		if (token !== generation) return;
		if (lyricTranslation.videoId !== track.videoId || lyricTranslation.lyricsKey !== key) return;
		lyricTranslation.origin = result.origin;
		lyricTranslation.fingerprint = result.fingerprint;
		lyricTranslation.translations = Object.fromEntries(
			result.translations.map((t) => [t.i, t.text])
		);
		lyricTranslation.hasResult = true;
		lyricTranslation.status = 'on';
		api.showLyricTranslation({
			videoId: track.videoId,
			fingerprint: result.fingerprint,
			origin: result.origin,
			translations: result.translations
		}).catch(() => {});
	} catch (e) {
		if (token !== generation) return;
		if (lyricTranslation.videoId !== track.videoId || lyricTranslation.lyricsKey !== key) return;
		lyricTranslation.status = 'error';
		lyricTranslation.error = errorText(e);
	}
}

/** Mini-player mirror refresh. Backend checks the lyric fingerprint before answering. */
export async function refreshTranslationMirror(
	videoId: string,
	key: string,
	lyrics: api.Lyrics | null
) {
	const token = ++mirrorToken;
	if (!videoId || !key || !lyrics) {
		lyricTranslationMirror.videoId = '';
		lyricTranslationMirror.lyricsKey = '';
		lyricTranslationMirror.translations = {};
		return;
	}
	try {
		const display = await api.activeLyricTranslation(videoId, toTranslationLines(lyrics));
		if (token !== mirrorToken) return;
		lyricTranslationMirror.videoId = videoId;
		lyricTranslationMirror.lyricsKey = key;
		lyricTranslationMirror.translations =
			display && display.visible && display.video_id === videoId
				? Object.fromEntries(display.translations.map((t) => [t.i, t.text]))
				: {};
	} catch {
		if (token !== mirrorToken) return;
		lyricTranslationMirror.videoId = '';
		lyricTranslationMirror.lyricsKey = '';
		lyricTranslationMirror.translations = {};
	}
}

// One watcher in the main window. Its first run only records the song already playing (startup or
// a window opening later), so nothing is reset on load; every later track change turns translation
// off and clears the mini-player mirror. The mini window runs no watcher of its own.
let lastVideoId: string | null = null;
if (!isMiniWindow) {
	$effect.root(() => {
		$effect(() => {
			const id = playback.now?.videoId ?? '';
			if (lastVideoId === null) {
				lastVideoId = id;
				return;
			}
			if (id === lastVideoId) return;
			lastVideoId = id;
			resetForSongChange();
		});
	});
}
