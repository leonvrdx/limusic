<script lang="ts">
	// Personal fork: DeepSeek API key for pt-BR lyric translation. The key is stored only in the
	// backend (settings row `deepseek_api_key`, outside UI_SETTINGS and backups). It is never read
	// back into this field: the component only learns configured / not configured.
	import { onMount } from 'svelte';
	import { Button } from '$lib/components/ui/button';
	import { Input } from '$lib/components/ui/input';
	import * as api from '$lib/api';
	import { t } from '$lib/i18n.svelte';

	let configured = $state(false);
	let keyInput = $state('');
	let busy = $state(false);
	let message = $state('');
	let error = $state('');

	onMount(() => {
		api
			.deepseekKeyStatus()
			.then((on) => (configured = on))
			.catch(() => {});
	});

	async function save() {
		if (busy) return;
		const key = keyInput.trim();
		if (!key) {
			error = t('settings.playback.deepseek_key_empty');
			return;
		}
		busy = true;
		error = '';
		message = '';
		try {
			await api.setDeepseekApiKey(key);
			configured = true;
			keyInput = ''; // never keep the secret in webview state after saving
			message = t('settings.playback.deepseek_saved');
		} catch (e) {
			error = typeof e === 'string' && e ? e : t('settings.playback.deepseek_save_failed');
		} finally {
			busy = false;
		}
	}

	async function remove() {
		if (busy) return;
		busy = true;
		error = '';
		message = '';
		try {
			await api.clearDeepseekApiKey();
			configured = false;
			keyInput = '';
			message = t('settings.playback.deepseek_removed');
		} catch {
			error = t('settings.playback.deepseek_save_failed');
		} finally {
			busy = false;
		}
	}
</script>

<div data-settings-card class="overflow-hidden rounded-xl border bg-card">
	<div data-setting-row class="px-4 py-3.5">
		<div class="flex flex-wrap items-center gap-2">
			<span class="text-sm font-medium">{t('settings.playback.deepseek_title')}</span>
			<span
				class="rounded-full px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide {configured
					? 'bg-primary/12 text-primary'
					: 'bg-muted text-muted-foreground'}"
			>
				{configured
					? t('settings.playback.deepseek_status_on')
					: t('settings.playback.deepseek_status_off')}
			</span>
		</div>
		<p class="mt-1 max-w-prose text-xs leading-relaxed text-muted-foreground">
			{t('settings.playback.deepseek_hint')}
		</p>
		<div class="mt-3 flex flex-wrap items-center gap-2">
			<Input
				class="h-8 min-w-0 flex-1 basis-56 font-mono text-xs"
				type="password"
				bind:value={keyInput}
				placeholder={t('settings.playback.deepseek_key_placeholder')}
				aria-label={t('settings.playback.deepseek_key_label')}
				autocomplete="off"
				spellcheck={false}
				onkeydown={(e) => e.key === 'Enter' && save()}
			/>
			<Button size="sm" disabled={busy || !keyInput.trim()} onclick={save}>
				{t('settings.playback.deepseek_save')}
			</Button>
			{#if configured}
				<Button
					variant="ghost"
					size="sm"
					class="text-muted-foreground"
					disabled={busy}
					onclick={remove}
				>
					{t('settings.playback.deepseek_remove')}
				</Button>
			{/if}
		</div>
		<p class="mt-2 max-w-prose text-xs leading-relaxed text-muted-foreground">
			{t('settings.playback.deepseek_key_hint')}
		</p>
		<p class="mt-1 max-w-prose text-xs leading-relaxed text-muted-foreground">
			{t('settings.playback.deepseek_needs_key')}
		</p>
		{#if error}
			<p class="mt-2 break-words text-xs text-destructive" role="alert">{error}</p>
		{:else if message}
			<p class="mt-2 break-words text-xs text-primary" role="status">{message}</p>
		{/if}
	</div>
</div>
