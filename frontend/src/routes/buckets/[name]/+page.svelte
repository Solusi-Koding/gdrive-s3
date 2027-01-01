<script lang="ts">
	import { untrack } from 'svelte';
	import { page } from '$app/state';
	import { goto } from '$app/navigation';
	import { api, uploadFile, type FolderStats, type Listing, type ObjectItem } from '#lib/api.js';
	import { bytes, date } from '#lib/format.js';
	import CopyButton from '#lib/components/app/copy-button.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import { Progress } from '#lib/components/ui/progress/index.js';
	import * as Dialog from '#lib/components/ui/dialog/index.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import FolderIcon from '@lucide/svelte/icons/folder';
	import FileIcon from '@lucide/svelte/icons/file';
	import UploadIcon from '@lucide/svelte/icons/upload';
	import FolderPlusIcon from '@lucide/svelte/icons/folder-plus';
	import DownloadIcon from '@lucide/svelte/icons/download';
	import InfoIcon from '@lucide/svelte/icons/info';
	import Trash2Icon from '@lucide/svelte/icons/trash-2';
	import SearchIcon from '@lucide/svelte/icons/search';
	import AlertTriangleIcon from '@lucide/svelte/icons/triangle-alert';
	import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
	import ArrowDownIcon from '@lucide/svelte/icons/arrow-down';
	import { SvelteSet } from 'svelte/reactivity';
	import { toast } from 'svelte-sonner';

	const bucket = $derived(page.params.name ?? '');
	const prefix = $derived(page.url.searchParams.get('prefix') ?? '');

	let listing = $state<Listing | null>(null);
	let loading = $state(true);
	let loadingMore = $state(false);
	let error = $state('');
	let filter = $state('');
	let fileInput = $state<HTMLInputElement | null>(null);
	let dragDepth = $state(0);
	let folderOpen = $state(false);
	let folderName = $state('');
	let folderError = $state('');
	let creatingFolder = $state(false);
	let toDelete = $state<string[] | null>(null);
	let deleting = $state(false);
	let detailItem = $state<ObjectItem | null>(null);

	type SortKey = 'name' | 'size' | 'modified';
	let sortBy = $state<SortKey>('name');
	let sortDesc = $state(false);
	let stats = $state<Map<string, FolderStats> | null>(null);
	let statsFailed = $state(false);
	let found = $state<{ text: string; objects: ObjectItem[]; truncated: boolean } | null>(null);
	let searching = $state(false);
	const selected = new SvelteSet<string>();

	const LINK_TTLS = [
		{ seconds: 3600, label: '1 hour' },
		{ seconds: 86400, label: '1 day' },
		{ seconds: 604800, label: '7 days' }
	];
	let linkTtl = $state(86400);
	let shareLink = $state('');
	let creatingLink = $state(false);

	const dragging = $derived(dragDepth > 0);

	type UploadJob = {
		id: number;
		key: string;
		size: number;
		progress: number;
		state: 'uploading' | 'done' | 'failed';
		error?: string;
		abort?: () => void;
	};
	let uploads = $state<UploadJob[]>([]);
	let nextId = 0;

	const crumbs = $derived.by(() => {
		const parts = prefix.split('/').filter(Boolean);
		return parts.map((p, i) => ({ label: p, prefix: parts.slice(0, i + 1).join('/') + '/' }));
	});

	const currentS3Uri = $derived(`s3://${bucket}/${prefix}`);

	function hrefFor(p: string) {
		const base = `/buckets/${encodeURIComponent(bucket)}`;
		return p ? `${base}?prefix=${encodeURIComponent(p)}` : base;
	}

	const apiBase = $derived(`/buckets/${encodeURIComponent(bucket)}`);

	let loadId = 0;
	async function load() {
		const id = ++loadId;
		loading = true;
		error = '';
		found = null;
		searching = false;
		selected.clear();
		loadStats(id);
		try {
			const result = await api.get<Listing>(`${apiBase}/objects?prefix=${encodeURIComponent(prefix)}`);
			if (id === loadId) listing = result;
		} catch (e) {
			if (id !== loadId) return;
			error = (e as Error).message;
			listing = null;
		} finally {
			if (id === loadId) loading = false;
		}
	}

	async function loadStats(id: number) {
		stats = null;
		statsFailed = false;
		try {
			const rows = await api.get<FolderStats[]>(`${apiBase}/folders?prefix=${encodeURIComponent(prefix)}`);
			if (id === loadId) stats = new Map(rows.map((r) => [r.prefix, r]));
		} catch {
			if (id === loadId) statsFailed = true;
		}
	}

	async function searchAll() {
		const text = filter.trim();
		if (!text) return;
		const id = loadId;
		searching = true;
		try {
			const res = await api.get<{ objects: ObjectItem[]; truncated: boolean }>(
				`${apiBase}/search?prefix=${encodeURIComponent(prefix)}&q=${encodeURIComponent(text)}`
			);
			if (id !== loadId || filter.trim() !== text) return;
			found = { text, ...res };
			selected.clear();
		} catch (e) {
			if (id === loadId) toast.error((e as Error).message);
		} finally {
			if (id === loadId) searching = false;
		}
	}

	function onFilterInput() {
		found = null;
		selected.clear();
	}

	function clearFilter() {
		filter = '';
		onFilterInput();
	}

	async function loadMore() {
		if (!listing?.next) return;
		const id = loadId;
		loadingMore = true;
		try {
			const more = await api.get<Listing>(
				`/buckets/${encodeURIComponent(bucket)}/objects?prefix=${encodeURIComponent(prefix)}&after=${encodeURIComponent(listing.next)}`
			);
			if (id !== loadId) return;
			listing = {
				prefixes: [...listing.prefixes, ...more.prefixes],
				objects: [...listing.objects, ...more.objects],
				truncated: more.truncated,
				next: more.next
			};
		} catch (e) {
			toast.error((e as Error).message);
		} finally {
			loadingMore = false;
		}
	}

	$effect(() => {
		void bucket;
		void prefix;
		filter = '';
		untrack(load);
	});

	function name(key: string) {
		return key.slice(prefix.length);
	}

	const visibleObjects = $derived((listing?.objects ?? []).filter((o) => o.key !== prefix));
	const totalVisible = $derived((listing?.prefixes.length ?? 0) + visibleObjects.length);

	const filteredPrefixes = $derived.by(() => {
		if (found) return [];
		const q = filter.trim().toLowerCase();
		const list = (listing?.prefixes ?? []).filter((p) => name(p).toLowerCase().includes(q));
		return sorted(list, (p) => ({
			name: name(p),
			size: stats?.get(p)?.size ?? 0,
			modified: stats?.get(p)?.last_modified ?? 0
		}));
	});

	const filteredObjects = $derived.by(() => {
		const q = filter.trim().toLowerCase();
		const list = found?.objects ?? visibleObjects.filter((o) => name(o.key).toLowerCase().includes(q));
		return sorted(list, (o) => ({ name: name(o.key), size: o.size, modified: o.last_modified }));
	});

	const visibleKeys = $derived([...filteredPrefixes, ...filteredObjects.map((o) => o.key)]);
	const allSelected = $derived(visibleKeys.length > 0 && visibleKeys.every((k) => selected.has(k)));

	const total = $derived.by(() => {
		let size = 0;
		let files = 0;
		for (const s of stats?.values() ?? []) {
			size += s.size;
			files += s.files;
		}
		return { size, files };
	});

	function sum(keys: string[]) {
		const sizes = new Map((found?.objects ?? listing?.objects ?? []).map((o) => [o.key, o.size]));
		let size = 0;
		let files = 0;
		for (const key of keys) {
			if (key.endsWith('/')) {
				const folder = stats?.get(key);
				if (!folder) return null;
				size += folder.size;
				files += folder.files;
			} else {
				size += sizes.get(key) ?? detailItem?.size ?? 0;
				files += 1;
			}
		}
		return `${fileCount(files)}, ${bytes(size)}`;
	}

	function fileCount(n: number) {
		return `${n.toLocaleString()} ${n === 1 ? 'file' : 'files'}`;
	}

	function sorted<T>(list: T[], fields: (item: T) => { name: string; size: number; modified: number }): T[] {
		const dir = sortDesc ? -1 : 1;
		return list
			.map((item) => ({ item, f: fields(item) }))
			.sort((a, b) => {
				const byName = a.f.name.localeCompare(b.f.name, undefined, { numeric: true });
				if (sortBy === 'name') return dir * byName;
				return dir * (a.f[sortBy] - b.f[sortBy]) || byName;
			})
			.map(({ item }) => item);
	}

	function sortOn(key: SortKey) {
		if (sortBy === key) sortDesc = !sortDesc;
		else {
			sortBy = key;
			sortDesc = key !== 'name';
		}
	}

	function toggle(key: string) {
		if (!selected.delete(key)) selected.add(key);
	}

	function toggleAll() {
		if (allSelected) selected.clear();
		else for (const k of visibleKeys) selected.add(k);
	}

	function showDetails(o: ObjectItem) {
		shareLink = '';
		detailItem = o;
	}

	async function createLink(key: string) {
		creatingLink = true;
		try {
			const { url } = await api.post<{ url: string }>(`${apiBase}/download-link`, { key, expires_in: linkTtl });
			if (detailItem?.key === key) shareLink = new URL(url, location.origin).href;
		} catch (e) {
			toast.error((e as Error).message);
		} finally {
			creatingLink = false;
		}
	}

	function startUploads(files: FileList | File[]) {
		const list = Array.from(files);
		if (list.length === 0) return;
		const pending: Promise<void>[] = [];
		for (const file of list) {
			const rel = (file as File & { webkitRelativePath?: string }).webkitRelativePath || file.name;
			const job: UploadJob = { id: nextId++, key: prefix + rel, size: file.size, progress: 0, state: 'uploading' };
			uploads = [...uploads, job];
			const { promise, abort } = uploadFile(bucket, job.key, file, (f) => update(job.id, { progress: f }));
			update(job.id, { abort });
			pending.push(
				promise
					.then(() => update(job.id, { state: 'done', progress: 1 }))
					.catch((e) => update(job.id, { state: 'failed', error: (e as Error).message }))
			);
		}
		Promise.allSettled(pending).then(load);
	}

	function update(id: number, patch: Partial<UploadJob>) {
		uploads = uploads.map((u) => (u.id === id ? { ...u, ...patch } : u));
	}

	function onDrop(e: DragEvent) {
		e.preventDefault();
		dragDepth = 0;
		if (e.dataTransfer?.files) startUploads(e.dataTransfer.files);
	}

	async function createFolder(e: SubmitEvent) {
		e.preventDefault();
		const n = folderName.trim().replace(/^\/+|\/+$/g, '');
		if (!n) {
			folderError = 'Enter a folder name.';
			return;
		}
		creatingFolder = true;
		folderError = '';
		try {
			await uploadFile(bucket, `${prefix}${n}/`, new File([], ''), () => {}).promise;
			folderOpen = false;
			folderName = '';
			await goto(hrefFor(`${prefix}${n}/`));
		} catch (err) {
			folderError = (err as Error).message;
		} finally {
			creatingFolder = false;
		}
	}

	async function download(o: ObjectItem) {
		try {
			const { url } = await api.post<{ url: string }>(`/buckets/${encodeURIComponent(bucket)}/download-link`, {
				key: o.key
			});
			window.location.assign(url);
		} catch (e) {
			toast.error((e as Error).message);
		}
	}

	async function remove() {
		if (!toDelete) return;
		const keys = toDelete;
		deleting = true;
		try {
			await api.post(`${apiBase}/objects/delete`, { keys });
			toast.success(keys.length === 1 ? `${name(keys[0])} deleted` : `${keys.length} items deleted`);
			if (detailItem && keys.includes(detailItem.key)) detailItem = null;
		} catch (e) {
			toast.error((e as Error).message);
		} finally {
			deleting = false;
			toDelete = null;
			const again = found !== null;
			await load();
			if (again) await searchAll();
		}
	}
</script>

{#snippet sortHead(key: SortKey, label: string, className = '')}
	<Table.Head class={className} aria-sort={sortBy === key ? (sortDesc ? 'descending' : 'ascending') : 'none'}>
		<button
			type="button"
			class="focus-visible:ring-ring inline-flex items-center gap-1 rounded-xs underline-offset-4 hover:underline focus-visible:ring-2 focus-visible:outline-none"
			onclick={() => sortOn(key)}
		>
			{label}
			{#if sortBy === key}
				{#if sortDesc}
					<ArrowDownIcon class="size-3.5" aria-hidden="true" />
				{:else}
					<ArrowUpIcon class="size-3.5" aria-hidden="true" />
				{/if}
			{/if}
		</button>
	</Table.Head>
{/snippet}

{#snippet selectBox(key: string)}
	<label class="-m-3 block shrink-0 p-3 md:m-0 md:p-0">
		<input
			type="checkbox"
			class="accent-brand block size-5 md:size-4"
			checked={selected.has(key)}
			onchange={() => toggle(key)}
			aria-label="Select {name(key)}"
		/>
	</label>
{/snippet}

<svelte:head><title>{bucket} · gdrive-s3</title></svelte:head>

<div
	class="min-h-[60vh]"
	role="region"
	aria-label="Bucket contents, drop files here to upload"
	ondragenter={(e) => {
		e.preventDefault();
		dragDepth += 1;
	}}
	ondragover={(e) => {
		e.preventDefault();
	}}
	ondragleave={() => {
		dragDepth = Math.max(0, dragDepth - 1);
	}}
	ondrop={onDrop}
>
	<div class="flex flex-wrap items-center justify-between gap-2">
		<nav aria-label="Path" class="text-muted-foreground flex flex-wrap items-center gap-1 text-sm">
			<a
				href="/buckets"
				class="hover:text-foreground focus-visible:ring-ring inline-flex min-h-9 items-center rounded-xs px-1 focus-visible:ring-2 focus-visible:outline-none md:min-h-0"
			>
				Buckets
			</a>
			<span aria-hidden="true">/</span>
			<a
				href={hrefFor('')}
				class="hover:text-foreground focus-visible:ring-ring inline-flex min-h-9 items-center rounded-xs px-1 font-mono focus-visible:ring-2 focus-visible:outline-none md:min-h-0"
			>
				{bucket}
			</a>
			{#each crumbs as c (c.prefix)}
				<span aria-hidden="true">/</span>
				<a
					href={hrefFor(c.prefix)}
					class="hover:text-foreground focus-visible:ring-ring inline-flex min-h-9 items-center rounded-xs px-1 font-mono break-all focus-visible:ring-2 focus-visible:outline-none md:min-h-0"
				>
					{c.label}
				</a>
			{/each}
		</nav>
		<CopyButton value={currentS3Uri} label="S3 URI" buttonLabel="Copy URI" variant="ghost" size="xs" />
	</div>

	<div class="mt-3 flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
		<h1 class="font-mono text-xl font-semibold tracking-tight break-all sm:text-2xl">
			{crumbs.at(-1)?.label ?? bucket}
		</h1>
		<div class="flex flex-wrap gap-2">
			<Button variant="outline" onclick={() => (folderOpen = true)}>
				<FolderPlusIcon class="size-4" aria-hidden="true" />
				New folder
			</Button>
			<Button variant="brand" onclick={() => fileInput?.click()}>
				<UploadIcon class="size-4" aria-hidden="true" />
				Upload files
			</Button>
			<input
				bind:this={fileInput}
				type="file"
				multiple
				class="hidden"
				onchange={(e) => {
					const input = e.currentTarget as HTMLInputElement;
					if (input.files) startUploads(input.files);
					input.value = '';
				}}
			/>
		</div>
	</div>

	{#if dragging}
		<div
			class="border-brand bg-brand/10 text-foreground mt-4 flex items-center justify-center gap-2 rounded-lg border-2 border-dashed px-4 py-5 text-sm font-medium"
			role="status"
		>
			<UploadIcon class="text-brand size-4" aria-hidden="true" />
			<span>Drop files to upload to <code class="font-mono">{currentS3Uri}</code></span>
		</div>
	{/if}

	{#if uploads.length > 0}
		<section class="bg-card mt-4 rounded-lg border p-3.5" aria-label="Uploads">
			<div class="flex flex-wrap items-center justify-between gap-2">
				<p class="text-sm font-medium tabular-nums">
					Uploads: {uploads.filter((u) => u.state === 'done').length} of {uploads.length} complete
				</p>
				<Button
					variant="ghost"
					size="xs"
					onclick={() => (uploads = uploads.filter((u) => u.state === 'uploading'))}
				>
					Clear finished
				</Button>
			</div>
			<ul class="mt-3 space-y-2.5">
				{#each uploads as u (u.id)}
					<li class="text-sm">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<span class="min-w-0 flex-1 truncate font-mono text-xs">{u.key}</span>
							<div class="flex shrink-0 items-center gap-2 text-xs tabular-nums">
								{#if u.state === 'uploading'}
									<span class="text-muted-foreground">{Math.round(u.progress * 100)}% of {bytes(u.size)}</span>
									<Button variant="ghost" size="xs" onclick={() => u.abort?.()}>Cancel</Button>
								{:else if u.state === 'done'}
									<span class="text-brand font-medium">Uploaded</span>
								{:else}
									<span class="text-destructive">Failed: {u.error}</span>
								{/if}
							</div>
						</div>
						{#if u.state === 'uploading'}
							<Progress value={u.progress * 100} class="mt-1.5" />
						{/if}
					</li>
				{/each}
			</ul>
		</section>
	{/if}

	{#if !loading && !error && totalVisible > 0}
		<div class="mt-5 flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
			<form
				class="flex w-full gap-2 sm:max-w-md"
				role="search"
				onsubmit={(e) => {
					e.preventDefault();
					searchAll();
				}}
			>
				<div class="relative min-w-0 flex-1">
					<SearchIcon
						class="text-muted-foreground pointer-events-none absolute top-1/2 left-3 size-4 -translate-y-1/2"
						aria-hidden="true"
					/>
					<Label for="object-filter" class="sr-only">Filter this folder, or press Enter to search subfolders</Label>
					<Input
						id="object-filter"
						bind:value={filter}
						oninput={onFilterInput}
						placeholder="Filter this folder..."
						class="pl-9"
					/>
				</div>
				{#if filter.trim() && !found}
					<Button type="submit" variant="outline" disabled={searching}>
						{searching ? 'Searching…' : 'Search subfolders'}
					</Button>
				{/if}
			</form>
			<p class="text-muted-foreground text-xs tabular-nums">
				{#if found}
					{fileCount(found.objects.length)} found
					{#if found.truncated}(first {found.objects.length} shown, refine the search for more){/if}
				{:else}
					{listing?.prefixes.length ?? 0} {(listing?.prefixes.length ?? 0) === 1 ? 'folder' : 'folders'},
					{fileCount(visibleObjects.length)}
					{#if listing?.truncated}(more available){/if}
					{#if stats}
						· {bytes(total.size)} total{#if listing?.prefixes.length}{' '}in {fileCount(total.files)}{/if}
					{/if}
				{/if}
			</p>
		</div>
		<div class="mt-3 flex items-center gap-2 md:hidden">
			<Label for="object-sort" class="text-muted-foreground shrink-0 text-xs">Sort by</Label>
			<select
				id="object-sort"
				bind:value={sortBy}
				onchange={() => (sortDesc = sortBy !== 'name')}
				class="bg-card border-input focus-visible:border-ring focus-visible:ring-ring/40 h-10 rounded-md border px-2.5 text-sm outline-none focus-visible:ring-2"
			>
				<option value="name">Name (A-Z)</option>
				<option value="size">Largest size</option>
				<option value="modified">Recently modified</option>
			</select>
		</div>
	{/if}

	{#if selected.size > 0}
		<div
			class="bg-card sticky top-2 z-10 mt-3 flex flex-wrap items-center justify-between gap-2 rounded-lg border px-3.5 py-2"
			role="status"
		>
			<p class="text-sm tabular-nums">
				<span class="font-medium">{selected.size} selected</span>
				{#if sum([...selected])}<span class="text-muted-foreground">· {sum([...selected])}</span>{/if}
			</p>
			<div class="flex gap-1">
				<Button variant="ghost" size="sm" onclick={() => selected.clear()}>Clear</Button>
				<Button variant="destructive-ghost" size="sm" onclick={() => (toDelete = [...selected])}>Delete selected</Button>
			</div>
		</div>
	{/if}

	<div class="mt-4">
		{#if loading}
			<div class="space-y-2.5" aria-busy="true" aria-label="Loading objects">
				<Skeleton class="h-12 w-full rounded-lg" />
				<Skeleton class="h-12 w-full rounded-lg" />
				<Skeleton class="h-12 w-full rounded-lg" />
			</div>
		{:else if error}
			<Alert.Root variant="destructive">
				<AlertTriangleIcon class="size-4" aria-hidden="true" />
				<Alert.Title>Could not list this {prefix ? 'folder' : 'bucket'}</Alert.Title>
				<Alert.Description>
					<p>{error}</p>
					<Button variant="outline" size="sm" class="mt-3" onclick={load}>Retry</Button>
				</Alert.Description>
			</Alert.Root>
		{:else if listing && totalVisible === 0}
			<div
				class={[
					'bg-card rounded-lg border border-dashed p-8 text-center sm:p-10',
					dragging && 'border-brand bg-brand/5'
				]}
			>
				<p class="font-medium">{prefix ? 'This folder is empty' : 'This bucket is empty'}</p>
				<p class="text-muted-foreground mt-1 text-sm">
					Drop files anywhere on this page, upload from your device, or push objects with any S3 client.
				</p>
				<Button variant="brand" class="mt-4" onclick={() => fileInput?.click()}>Choose files to upload</Button>
			</div>
		{:else if listing && filteredPrefixes.length === 0 && filteredObjects.length === 0}
			<div class="bg-card rounded-lg border border-dashed p-8 text-center">
				<p class="font-medium">No items match "{filter}"</p>
				<p class="text-muted-foreground mt-1 text-sm">
					{#if found}
						Nothing in <code class="font-mono text-xs">{prefix || '/'}</code> or its subfolders has that in its name.
					{:else}
						Only items loaded from <code class="font-mono text-xs">{prefix || '/'}</code> were checked.
					{/if}
				</p>
				<div class="mt-3 flex justify-center gap-2">
					{#if !found}
						<Button variant="outline" size="sm" onclick={searchAll} disabled={searching}>
							{searching ? 'Searching…' : 'Search subfolders'}
						</Button>
					{/if}
					<Button variant="outline" size="sm" onclick={clearFilter}>Clear filter</Button>
				</div>
			</div>
		{:else if listing}
			<!-- Desktop and tablet table -->
			<div
				class={[
					'bg-card hidden overflow-x-auto rounded-lg border md:block',
					dragging && 'border-brand ring-brand/30 ring-2'
				]}
			>
				<Table.Root>
					<Table.Header>
						<Table.Row>
							<Table.Head class="w-10">
								<input
									type="checkbox"
									class="accent-brand block size-4"
									checked={allSelected}
									indeterminate={selected.size > 0 && !allSelected}
									onchange={toggleAll}
									aria-label="Select all"
								/>
							</Table.Head>
							{@render sortHead('name', 'Name')}
							{@render sortHead('size', 'Size', 'text-right')}
							<Table.Head class="hidden lg:table-cell">Type</Table.Head>
							{@render sortHead('modified', 'Modified')}
							<Table.Head class="text-right">Actions</Table.Head>
						</Table.Row>
					</Table.Header>
					<Table.Body>
						{#each filteredPrefixes as p (p)}
							{@const folder = stats?.get(p)}
							<Table.Row>
								<Table.Cell>{@render selectBox(p)}</Table.Cell>
								<Table.Cell>
									<a
										href={hrefFor(p)}
										class="focus-visible:ring-ring inline-flex items-center gap-2 rounded-xs font-mono font-medium underline-offset-4 hover:underline focus-visible:ring-2 focus-visible:outline-none"
									>
										<FolderIcon class="text-brand size-4 shrink-0" aria-hidden="true" />
										<span class="break-all">{name(p)}</span>
									</a>
								</Table.Cell>
								<Table.Cell class="text-right whitespace-nowrap tabular-nums">
									{#if folder}
										{bytes(folder.size)}
										<span class="text-muted-foreground block text-xs">{fileCount(folder.files)}</span>
									{:else if statsFailed}
										<span class="text-muted-foreground">n/a</span>
									{:else}
										<Skeleton class="ml-auto h-4 w-16" />
									{/if}
								</Table.Cell>
								<Table.Cell class="text-muted-foreground hidden lg:table-cell">Folder</Table.Cell>
								<Table.Cell class="text-muted-foreground whitespace-nowrap">
									{folder ? date(folder.last_modified) : ''}
								</Table.Cell>
								<Table.Cell class="text-right">
									<Button variant="destructive-ghost" size="sm" onclick={() => (toDelete = [p])}>
										Delete
									</Button>
								</Table.Cell>
							</Table.Row>
						{/each}
						{#each filteredObjects as o (o.key)}
							<Table.Row>
								<Table.Cell>{@render selectBox(o.key)}</Table.Cell>
								<Table.Cell class="max-w-md">
									<button
										type="button"
										class="focus-visible:ring-ring inline-flex max-w-full items-center gap-2 rounded-xs text-left font-mono hover:underline underline-offset-4 focus-visible:ring-2 focus-visible:outline-none"
										onclick={() => showDetails(o)}
									>
										<FileIcon class="text-muted-foreground size-4 shrink-0" aria-hidden="true" />
										<span class="truncate" title={o.key}>{name(o.key)}</span>
									</button>
								</Table.Cell>
								<Table.Cell class="text-right whitespace-nowrap tabular-nums">{bytes(o.size)}</Table.Cell>
								<Table.Cell class="text-muted-foreground hidden max-w-[12rem] truncate lg:table-cell" title={o.content_type}>
									{o.content_type}
								</Table.Cell>
								<Table.Cell class="text-muted-foreground whitespace-nowrap">{date(o.last_modified)}</Table.Cell>
								<Table.Cell class="text-right">
									<div class="inline-flex items-center justify-end gap-1">
										<Button variant="ghost" size="sm" onclick={() => download(o)}>Download</Button>
										<Button
											variant="ghost"
											size="icon-sm"
											onclick={() => showDetails(o)}
											aria-label="Details for {name(o.key)}"
										>
											<InfoIcon class="size-4" aria-hidden="true" />
										</Button>
										<Button
											variant="destructive-ghost"
											size="sm"
											onclick={() => (toDelete = [o.key])}
										>
											Delete
										</Button>
									</div>
								</Table.Cell>
							</Table.Row>
						{/each}
					</Table.Body>
				</Table.Root>
			</div>

			<!-- Mobile stacked card list -->
			<ul class="space-y-2.5 md:hidden">
				{#each filteredPrefixes as p (p)}
					{@const folder = stats?.get(p)}
					<li class="bg-card flex items-center justify-between gap-2.5 rounded-lg border p-3.5">
						{@render selectBox(p)}
						<a
							href={hrefFor(p)}
							class="focus-visible:ring-ring inline-flex min-h-11 min-w-0 flex-1 items-center gap-2.5 rounded-xs font-mono text-sm font-medium focus-visible:ring-2 focus-visible:outline-none"
						>
							<FolderIcon class="text-brand size-4 shrink-0" aria-hidden="true" />
							<span class="min-w-0">
								<span class="block break-all">{name(p)}</span>
								{#if folder}
									<span class="text-muted-foreground mt-0.5 block font-sans text-xs font-normal tabular-nums">
										{bytes(folder.size)} · {fileCount(folder.files)}
									</span>
								{/if}
							</span>
						</a>
						<Button
							variant="destructive-ghost"
							size="icon-sm"
							onclick={() => (toDelete = [p])}
							aria-label="Delete folder {name(p)}"
						>
							<Trash2Icon class="size-4" aria-hidden="true" />
						</Button>
					</li>
				{/each}
				{#each filteredObjects as o (o.key)}
					<li class="bg-card rounded-lg border p-3.5">
						<button
							type="button"
							class="focus-visible:ring-ring flex w-full items-start gap-2.5 rounded-xs text-left focus-visible:ring-2 focus-visible:outline-none"
							onclick={() => showDetails(o)}
						>
							<FileIcon class="text-muted-foreground mt-0.5 size-4 shrink-0" aria-hidden="true" />
							<div class="min-w-0 flex-1">
								<p class="font-mono text-sm font-medium break-all">{name(o.key)}</p>
								<p class="text-muted-foreground mt-1 text-xs tabular-nums">
									{bytes(o.size)} · {date(o.last_modified)}
								</p>
							</div>
						</button>
						<div class="mt-3 flex items-center gap-2.5 border-t pt-2.5">
							{@render selectBox(o.key)}
							<Button variant="outline" size="sm" class="flex-1" onclick={() => download(o)}>
								<DownloadIcon class="size-3.5" aria-hidden="true" />
								Download
							</Button>
							<Button variant="ghost" size="sm" onclick={() => showDetails(o)}>
								<InfoIcon class="size-3.5" aria-hidden="true" />
								Details
							</Button>
							<Button
								variant="destructive-ghost"
								size="icon-sm"
								onclick={() => (toDelete = [o.key])}
								aria-label="Delete {name(o.key)}"
							>
								<Trash2Icon class="size-4" aria-hidden="true" />
							</Button>
						</div>
					</li>
				{/each}
			</ul>

			{#if listing.truncated && !found}
				<div class="mt-4 text-center">
					<Button variant="outline" onclick={loadMore} disabled={loadingMore}>
						{loadingMore ? 'Loading…' : 'Load more objects'}
					</Button>
				</div>
			{/if}
		{/if}
	</div>
</div>

<!-- Object detail dialog -->
<Dialog.Root open={detailItem !== null} onOpenChange={(o) => !o && (detailItem = null)}>
	<Dialog.Content class="sm:max-w-lg">
		{#if detailItem}
			{@const item = detailItem}
			{@const metaEntries = Object.entries(item.metadata ?? {})}
			<Dialog.Header>
				<Dialog.Title class="pr-8 font-mono text-base break-all">{name(item.key)}</Dialog.Title>
				<Dialog.Description>Object properties stored in SQLite index.</Dialog.Description>
			</Dialog.Header>
			<dl class="min-w-0 space-y-3 text-sm">
				<div class="space-y-1">
					<dt class="text-muted-foreground text-xs">Full key</dt>
					<dd class="flex items-center gap-2">
						<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
							{item.key}
						</code>
						<CopyButton value={item.key} label="Object key" iconOnly />
					</dd>
				</div>
				<div class="space-y-1">
					<dt class="text-muted-foreground text-xs">S3 URI</dt>
					<dd class="flex items-center gap-2">
						<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
							s3://{bucket}/{item.key}
						</code>
						<CopyButton value={`s3://${bucket}/${item.key}`} label="S3 URI" iconOnly />
					</dd>
				</div>
				<div class="grid grid-cols-2 gap-3">
					<div>
						<dt class="text-muted-foreground text-xs">Size</dt>
						<dd class="mt-0.5 font-medium tabular-nums">
							{bytes(item.size)}
							<span class="text-muted-foreground block text-xs font-normal">{item.size.toLocaleString()} B</span>
						</dd>
					</div>
					<div>
						<dt class="text-muted-foreground text-xs">Last modified</dt>
						<dd class="mt-0.5">{date(item.last_modified)}</dd>
					</div>
				</div>
				<div class="space-y-1">
					<dt class="text-muted-foreground text-xs">Content type</dt>
					<dd class="font-mono text-xs break-all">{item.content_type}</dd>
				</div>
				<div class="space-y-1">
					<dt class="text-muted-foreground text-xs">ETag</dt>
					<dd class="flex items-center gap-2">
						<code class="bg-muted min-w-0 flex-1 rounded-md border px-2.5 py-1.5 font-mono text-xs break-all select-all">
							{item.etag}
						</code>
						<CopyButton value={item.etag} label="ETag" iconOnly />
					</dd>
				</div>
				{#if metaEntries.length > 0}
					<div class="space-y-1.5 border-t pt-3">
						<dt class="text-muted-foreground text-xs">User metadata</dt>
						<dd class="bg-muted/50 divide-y rounded-md border text-xs">
							{#each metaEntries as [k, v] (k)}
								<div class="grid grid-cols-1 gap-1 px-2.5 py-1.5 sm:grid-cols-[8rem_minmax(0,1fr)]">
									<span class="text-muted-foreground font-mono break-all">{k}</span>
									<span class="font-mono break-all">{v}</span>
								</div>
							{/each}
						</dd>
					</div>
				{/if}
				<div class="space-y-1.5 border-t pt-3">
					<dt class="text-muted-foreground text-xs">Share link: anyone who has it can download this file until it expires</dt>
					<dd class="space-y-2">
						<div class="flex items-center gap-2">
							<Label for="link-ttl" class="sr-only">Link expires after</Label>
							<select
								id="link-ttl"
								bind:value={linkTtl}
								onchange={() => (shareLink = '')}
								class="bg-card border-input focus-visible:border-ring focus-visible:ring-ring/40 h-9 rounded-md border px-2.5 text-sm outline-none focus-visible:ring-2"
							>
								{#each LINK_TTLS as t (t.seconds)}
									<option value={t.seconds}>{t.label}</option>
								{/each}
							</select>
							<Button variant="outline" disabled={creatingLink} onclick={() => createLink(item.key)}>
								{creatingLink ? 'Creating…' : 'Create link'}
							</Button>
						</div>
						{#if shareLink}
							<div class="flex items-center gap-2">
								<code class="bg-muted min-w-0 flex-1 truncate rounded-md border px-2.5 py-1.5 font-mono text-xs select-all">
									{shareLink}
								</code>
								<CopyButton value={shareLink} label="Share link" iconOnly />
							</div>
						{/if}
					</dd>
				</div>
			</dl>
			<Dialog.Footer class="gap-2">
				<Button
					variant="destructive-ghost"
					onclick={() => (toDelete = [item.key])}
				>
					Delete
				</Button>
				<Button variant="brand" onclick={() => download(item)}>
					<DownloadIcon class="size-4" aria-hidden="true" />
					Download
				</Button>
			</Dialog.Footer>
		{/if}
	</Dialog.Content>
</Dialog.Root>

<Dialog.Root
	bind:open={folderOpen}
	onOpenChange={(o) => {
		if (!o) folderError = '';
	}}
>
	<Dialog.Content>
		<form onsubmit={createFolder} class="space-y-4" novalidate>
			<Dialog.Header>
				<Dialog.Title>New folder</Dialog.Title>
				<Dialog.Description>
					S3 has no real directories. This creates an empty <code class="font-mono text-xs">name/</code> marker object.
				</Dialog.Description>
			</Dialog.Header>
			<div class="space-y-2">
				<Label for="folder-name">Folder name</Label>
				<Input
					id="folder-name"
					bind:value={folderName}
					placeholder="archives"
					class="font-mono"
					aria-invalid={folderError ? true : undefined}
					aria-describedby={folderError ? 'folder-create-error' : undefined}
				/>
				{#if folderError}
					<p id="folder-create-error" class="text-destructive text-sm" role="alert">{folderError}</p>
				{/if}
			</div>
			<Dialog.Footer>
				<Button type="button" variant="outline" onclick={() => (folderOpen = false)}>Cancel</Button>
				<Button type="submit" variant="brand" disabled={creatingFolder}>
					{creatingFolder ? 'Creating…' : 'Create folder'}
				</Button>
			</Dialog.Footer>
		</form>
	</Dialog.Content>
</Dialog.Root>

<AlertDialog.Root open={toDelete !== null} onOpenChange={(o) => !o && (toDelete = null)}>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>
				{#if toDelete && toDelete.length > 1}
					Delete {toDelete.length} items?
				{:else}
					Delete {toDelete?.[0]?.endsWith('/') ? 'folder' : 'object'}?
				{/if}
			</AlertDialog.Title>
			<AlertDialog.Description>
				{#if toDelete}
					{@const contents = sum(toDelete)}
					{#if toDelete.length > 1}
						The selected items{toDelete.some((k) => k.endsWith('/')) ? ', including everything inside the folders,' : ''}
					{:else}
						<span class="font-mono break-all">{toDelete[0]}</span>
						{toDelete[0]?.endsWith('/') ? 'and every object under it' : ''}
					{/if}
					will be removed from Google Drive{contents ? ` (${contents})` : ''}. This cannot be undone.
				{/if}
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={deleting}>Keep it</AlertDialog.Cancel>
			<AlertDialog.Action variant="destructive" disabled={deleting} onclick={remove}>
				{deleting ? 'Deleting…' : 'Delete'}
			</AlertDialog.Action>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
