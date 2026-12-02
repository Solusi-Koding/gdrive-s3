<script lang="ts">
	import { api, type Settings } from '#lib/api.js';
	import CopyButton from '#lib/components/app/copy-button.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import FileUpIcon from '@lucide/svelte/icons/file-up';
	import { toast } from 'svelte-sonner';

	let { settings, onsaved }: { settings: Settings; onsaved: (s: Settings) => void } = $props();

	let dragging = $state(false);
	let saving = $state(false);
	let error = $state('');
	let clientId = $state('');
	let clientSecret = $state('');
	let fileInput = $state<HTMLInputElement | null>(null);

	const console_ = 'https://console.cloud.google.com';
	const steps = [
		{ text: 'Enable the Google Drive API in a Google Cloud project.', href: `${console_}/apis/library/drive.googleapis.com` },
		{ text: 'Set up Google Auth Platform: app name, support email, audience External.', href: `${console_}/auth/branding` },
		{
			text: 'Under Audience, publish the app. While it stays in Testing, add every Drive account as a test user; their access then expires after 7 days.',
			href: `${console_}/auth/audience`
		},
		{ text: 'Create an OAuth client of type Web application with the redirect URI below.', href: `${console_}/auth/clients/create` }
	];

	async function save(id: string, secret: string) {
		saving = true;
		error = '';
		try {
			const s = await api.put<Settings>('/settings', { google_client_id: id, google_client_secret: secret });
			toast.success('Google OAuth client saved. You can connect accounts now.');
			onsaved(s);
		} catch (e) {
			error = (e as Error).message;
		} finally {
			saving = false;
		}
	}

	async function useFile(file: File | undefined) {
		if (!file) return;
		error = '';
		let parsed: unknown;
		try {
			parsed = JSON.parse(await file.text());
		} catch {
			error = `${file.name} is not a JSON file.`;
			return;
		}
		const root = parsed as { web?: Record<string, unknown>; installed?: unknown };
		if (!root.web) {
			error = root.installed
				? 'This client is a Desktop app. Create a client of type Web application instead.'
				: 'This is not an OAuth client file from Google Cloud.';
			return;
		}
		const { client_id, client_secret, redirect_uris } = root.web as {
			client_id?: string;
			client_secret?: string;
			redirect_uris?: string[];
		};
		if (!client_id || !client_secret) {
			error = 'The file has no client ID or secret. Download it again from the client page.';
			return;
		}
		if (settings.redirect_uri && !(redirect_uris ?? []).includes(settings.redirect_uri)) {
			toast.warning('The redirect URI below is missing from this client. Add it in Google Cloud or sign-in will fail.', {
				duration: 12000
			});
		}
		await save(client_id, client_secret);
	}

	function onDrop(e: DragEvent) {
		e.preventDefault();
		dragging = false;
		useFile(e.dataTransfer?.files[0]);
	}

	function saveManual(e: SubmitEvent) {
		e.preventDefault();
		if (!clientId.trim() || !clientSecret.trim()) {
			error = 'Fill in both the client ID and the client secret.';
			return;
		}
		save(clientId.trim(), clientSecret.trim());
	}
</script>

<div class="space-y-5">
	<ol class="space-y-2.5 text-sm">
		{#each steps as step, i (step.href)}
			<li class="flex gap-3">
				<span
					class="bg-muted text-muted-foreground flex size-6 shrink-0 items-center justify-center rounded-full text-xs font-medium"
					>{i + 1}</span
				>
				<span class="min-w-0 pt-0.5">
					{step.text}
					<a
						href={step.href}
						target="_blank"
						rel="noopener noreferrer"
						class="text-brand inline-flex items-center gap-1 font-medium whitespace-nowrap hover:underline"
					>
						Open<ExternalLinkIcon class="size-3.5" aria-hidden="true" />
					</a>
				</span>
			</li>
		{/each}
		<li class="flex gap-3">
			<span
				class="bg-muted text-muted-foreground flex size-6 shrink-0 items-center justify-center rounded-full text-xs font-medium"
				>{steps.length + 1}</span
			>
			<span class="min-w-0 pt-0.5">Click <strong>Download JSON</strong> on the new client and drop the file here.</span>
		</li>
	</ol>

	<div>
		<p class="text-muted-foreground mb-1.5 text-xs">Authorized redirect URI</p>
		<div class="flex items-center gap-2">
			<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
				{settings.redirect_uri ?? ''}
			</code>
			<CopyButton value={settings.redirect_uri ?? ''} label="Redirect URI" iconOnly />
		</div>
	</div>

	<button
		type="button"
		class={[
			'focus-visible:ring-ring flex w-full flex-col items-center gap-2 rounded-lg border-2 border-dashed px-4 py-7 text-center text-sm transition-colors focus-visible:ring-2 focus-visible:outline-none',
			dragging ? 'border-brand bg-brand/5' : 'hover:bg-muted/50'
		]}
		disabled={saving}
		onclick={() => fileInput?.click()}
		ondragover={(e) => {
			e.preventDefault();
			dragging = true;
		}}
		ondragleave={() => (dragging = false)}
		ondrop={onDrop}
	>
		<FileUpIcon class="text-muted-foreground size-6" aria-hidden="true" />
		<span class="font-medium">{saving ? 'Saving…' : 'Drop the client JSON file or click to choose it'}</span>
		<span class="text-muted-foreground text-xs">client_secret_….apps.googleusercontent.com.json</span>
	</button>
	<input
		bind:this={fileInput}
		type="file"
		accept="application/json,.json"
		class="sr-only"
		tabindex="-1"
		aria-hidden="true"
		onchange={(e) => {
			useFile(e.currentTarget.files?.[0]);
			e.currentTarget.value = '';
		}}
	/>

	{#if error}
		<p class="text-destructive text-sm" role="alert">{error}</p>
	{/if}

	<details class="text-sm">
		<summary class="text-muted-foreground hover:text-foreground cursor-pointer select-none">
			No JSON file? Enter the client ID and secret instead
		</summary>
		<form class="mt-3 space-y-3" onsubmit={saveManual} novalidate>
			<div class="space-y-1.5">
				<Label for="oauth-client-id">Client ID</Label>
				<Input id="oauth-client-id" bind:value={clientId} class="font-mono text-xs" placeholder="1234-abc.apps.googleusercontent.com" />
			</div>
			<div class="space-y-1.5">
				<Label for="oauth-client-secret">Client secret</Label>
				<Input
					id="oauth-client-secret"
					type="password"
					bind:value={clientSecret}
					class="font-mono text-xs"
					placeholder={settings.google_client_secret_set ? 'Saved on server. Enter a new value to replace it.' : 'GOCSPX-…'}
					autocomplete="off"
				/>
			</div>
			<Button type="submit" variant="outline" size="sm" disabled={saving}>{saving ? 'Saving…' : 'Save'}</Button>
		</form>
	</details>
</div>
