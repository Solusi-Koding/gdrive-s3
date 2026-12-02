<script lang="ts">
	import { api, type AccessKey, type Settings } from '#lib/api.js';
	import { date } from '#lib/format.js';
	import CopyButton from '#lib/components/app/copy-button.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import PlusIcon from '@lucide/svelte/icons/plus';
	import AlertTriangleIcon from '@lucide/svelte/icons/triangle-alert';
	import { toast } from 'svelte-sonner';

	let keys = $state<AccessKey[]>([]);
	let settings = $state<Settings | null>(null);
	let loading = $state(true);
	let error = $state('');
	let createOpen = $state(false);
	let creating = $state(false);
	let keyName = $state('');
	let created = $state<{ access_key: string; secret_key: string; name: string } | null>(null);
	let toDelete = $state<AccessKey | null>(null);
	let revoking = $state(false);

	async function load() {
		loading = true;
		error = '';
		try {
			[keys, settings] = await Promise.all([api.get<AccessKey[]>('/keys'), api.get<Settings>('/settings')]);
		} catch (e) {
			error = (e as Error).message;
		} finally {
			loading = false;
		}
	}
	load();

	const createdCliSnippet = $derived(
		created && settings
			? `aws configure set aws_access_key_id ${created.access_key}\naws configure set aws_secret_access_key ${created.secret_key}\naws --endpoint-url ${settings.s3_endpoint} s3 ls`
			: ''
	);

	async function create(e: SubmitEvent) {
		e.preventDefault();
		creating = true;
		try {
			created = await api.post('/keys', { name: keyName });
			keyName = '';
			await load();
		} catch (err) {
			toast.error((err as Error).message);
		} finally {
			creating = false;
		}
	}

	async function remove() {
		if (!toDelete) return;
		const k = toDelete;
		revoking = true;
		try {
			await api.del(`/keys/${encodeURIComponent(k.access_key)}`);
			toast.success(`Key ${k.name} revoked`);
			await load();
		} catch (e) {
			toast.error((e as Error).message);
		} finally {
			revoking = false;
			toDelete = null;
		}
	}

	function closeCreate() {
		createOpen = false;
		created = null;
	}
</script>

<svelte:head><title>Access keys · gdrive-s3</title></svelte:head>

<div class="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
	<div class="space-y-1">
		<h1 class="text-xl font-semibold tracking-tight sm:text-2xl">Access keys</h1>
		<p class="text-muted-foreground text-sm">
			S3 clients sign requests with these credentials. Every key has full read and write access to all buckets.
		</p>
	</div>
	<Button variant="brand" onclick={() => (createOpen = true)} class="self-start sm:self-auto">
		<PlusIcon class="size-4" aria-hidden="true" />
		Create access key
	</Button>
</div>

<div class="mt-6">
	{#if loading}
		<div class="space-y-2.5" aria-busy="true" aria-label="Loading keys">
			<Skeleton class="h-14 w-full rounded-lg" />
			<Skeleton class="h-14 w-full rounded-lg" />
		</div>
	{:else if error}
		<Alert.Root variant="destructive">
			<AlertTriangleIcon class="size-4" aria-hidden="true" />
			<Alert.Title>Could not load access keys</Alert.Title>
			<Alert.Description>
				<p>{error}</p>
				<Button variant="outline" size="sm" class="mt-3" onclick={load}>Retry</Button>
			</Alert.Description>
		</Alert.Root>
	{:else if keys.length === 0}
		<div class="bg-card rounded-lg border border-dashed p-8 text-center sm:p-10">
			<p class="font-medium">No access keys</p>
			<p class="text-muted-foreground mt-1 text-sm">S3 clients cannot authenticate until at least one key exists.</p>
			<Button variant="brand" class="mt-4" onclick={() => (createOpen = true)}>Create the first key</Button>
		</div>
	{:else}
		<!-- Desktop and tablet table -->
		<div class="bg-card hidden overflow-x-auto rounded-lg border md:block">
			<Table.Root>
				<Table.Header>
					<Table.Row>
						<Table.Head>Name</Table.Head>
						<Table.Head>Access key ID</Table.Head>
						<Table.Head>Created</Table.Head>
						<Table.Head class="text-right">Actions</Table.Head>
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each keys as k (k.access_key)}
						<Table.Row>
							<Table.Cell class="font-medium">{k.name}</Table.Cell>
							<Table.Cell>
								<div class="inline-flex items-center gap-1.5">
									<code class="font-mono text-xs select-all">{k.access_key}</code>
									<CopyButton value={k.access_key} label="Access key ID" variant="ghost" iconOnly />
								</div>
							</Table.Cell>
							<Table.Cell class="text-muted-foreground whitespace-nowrap">{date(k.created_at)}</Table.Cell>
							<Table.Cell class="text-right">
								<Button variant="destructive-ghost" size="sm" onclick={() => (toDelete = k)}>Revoke</Button>
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		</div>

		<!-- Mobile card list -->
		<ul class="space-y-2.5 md:hidden">
			{#each keys as k (k.access_key)}
				<li class="bg-card space-y-3 rounded-lg border p-4">
					<div class="flex items-start justify-between gap-2">
						<div>
							<p class="font-medium">{k.name}</p>
							<p class="text-muted-foreground mt-0.5 text-xs">Created {date(k.created_at)}</p>
						</div>
					</div>
					<div class="flex items-center gap-2">
						<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
							{k.access_key}
						</code>
						<CopyButton value={k.access_key} label="Access key ID" iconOnly />
					</div>
					<div class="flex justify-end border-t pt-2.5">
						<Button variant="destructive-ghost" size="sm" onclick={() => (toDelete = k)}>Revoke key</Button>
					</div>
				</li>
			{/each}
		</ul>
	{/if}
</div>

<Dialog.Root open={createOpen} onOpenChange={(o) => !o && closeCreate()}>
	<Dialog.Content class={created ? 'sm:max-w-lg' : undefined}>
		{#if created}
			<Dialog.Header>
				<Dialog.Title class="pr-8 break-words">Key {created.name} created</Dialog.Title>
				<Dialog.Description>
					Copy the secret access key now. It will not be shown again.
				</Dialog.Description>
			</Dialog.Header>
			<div class="min-w-0 space-y-3">
				{#each [['Access key ID', created.access_key], ['Secret access key', created.secret_key]] as [label, value] (label)}
					<div class="space-y-1">
						<p class="text-muted-foreground text-xs">{label}</p>
						<div class="flex items-center gap-2">
							<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
								{value}
							</code>
							<CopyButton {value} {label} />
						</div>
					</div>
				{/each}
				{#if createdCliSnippet}
					<div class="space-y-1.5 border-t pt-3">
						<div class="flex items-center justify-between gap-2">
							<p class="text-muted-foreground text-xs">Ready-to-run AWS CLI setup</p>
							<CopyButton value={createdCliSnippet} label="AWS CLI commands" variant="ghost" size="xs" />
						</div>
						<pre class="bg-muted/60 overflow-x-auto rounded-md border p-3 font-mono text-xs leading-relaxed">{createdCliSnippet}</pre>
					</div>
				{/if}
			</div>
			<Dialog.Footer>
				<Button variant="brand" onclick={closeCreate}>I saved the secret</Button>
			</Dialog.Footer>
		{:else}
			<form onsubmit={create} class="space-y-4">
				<Dialog.Header>
					<Dialog.Title>Create access key</Dialog.Title>
					<Dialog.Description>
						Name it after the app or machine that uses it so it is easy to identify and revoke later.
					</Dialog.Description>
				</Dialog.Header>
				<div class="space-y-2">
					<Label for="key-name">Name</Label>
					<Input id="key-name" bind:value={keyName} placeholder="backup-server" />
				</div>
				<Dialog.Footer>
					<Button type="button" variant="outline" onclick={closeCreate}>Cancel</Button>
					<Button type="submit" variant="brand" disabled={creating}>{creating ? 'Creating…' : 'Create key'}</Button>
				</Dialog.Footer>
			</form>
		{/if}
	</Dialog.Content>
</Dialog.Root>

<AlertDialog.Root open={toDelete !== null} onOpenChange={(o) => !o && (toDelete = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>Revoke {toDelete?.name}?</AlertDialog.Title>
			<AlertDialog.Description>
				Clients authenticating with <span class="font-mono break-all">{toDelete?.access_key}</span> will be rejected
				immediately.
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={revoking}>Keep key</AlertDialog.Cancel>
			<AlertDialog.Action variant="destructive" disabled={revoking} onclick={remove}>
				{revoking ? 'Revoking…' : 'Revoke key'}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
