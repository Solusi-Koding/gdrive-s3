<script lang="ts">
	import type { Account } from '#lib/api.js';
	import { bytes } from '#lib/format.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { cn } from '#lib/utils.js';
	import XIcon from '@lucide/svelte/icons/x';

	let {
		accounts,
		class: className = '',
		showLabels = true,
		compact = false,
		interactive = true
	}: {
		accounts: Account[];
		class?: string;
		showLabels?: boolean;
		compact?: boolean;
		interactive?: boolean;
	} = $props();

	let selectedId = $state<string | null>(null);
	let hoveredId = $state<string | null>(null);

	const largest = $derived(Math.max(1, ...accounts.map((a) => a.quota_total ?? 0)));

	// Unlimited (Workspace) accounts have no fixed quota, so they take the width of the largest known account.
	const segments = $derived(
		accounts.map((a) => {
			const total = a.quota_total ?? Math.max(largest, a.quota_used * 1.25);
			const stored = Math.min(a.stored_bytes, total);
			const other = Math.min(Math.max(0, a.quota_used - a.stored_bytes), total - stored);
			const free = a.quota_total == null ? null : Math.max(0, a.quota_total - a.quota_used);
			return {
				account: a,
				weight: Math.max(1, total),
				storedPct: total > 0 ? (stored / total) * 100 : 0,
				otherPct: total > 0 ? (other / total) * 100 : 0,
				free,
				label: `${a.email}: ${bytes(a.stored_bytes)} stored by gdrive-s3, ${bytes(other)} other Drive files, ${free == null ? 'unlimited free' : `${bytes(free)} free`} of ${a.quota_total == null ? 'unlimited' : bytes(a.quota_total)}`
			};
		})
	);

	const canInspect = $derived(interactive && !compact && segments.length > 0);
	const activeSegment = $derived.by(() => {
		if (!canInspect) return null;
		const id = selectedId ?? hoveredId;
		return id ? (segments.find((s) => s.account.id === id) ?? null) : null;
	});

	function toggleSelect(id: string) {
		if (!canInspect) return;
		selectedId = selectedId === id ? null : id;
	}
</script>

<div class={cn('w-full', className)}>
	<div
		class={cn('flex w-full gap-1', compact ? 'h-2.5' : 'h-11 sm:h-5')}
		role="group"
		aria-label="Storage pool capacity across {segments.length} {segments.length === 1 ? 'account' : 'accounts'}"
	>
		{#each segments as s (s.account.id)}
			{@const isSelected = selectedId === s.account.id}
			{@const isActive = activeSegment?.account.id === s.account.id}
			{#if canInspect}
				<button
					type="button"
					class="group flex h-full items-center rounded-sm py-2 sm:py-0 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-1 focus-visible:ring-offset-background focus-visible:outline-none"
					style="flex-grow: {s.weight}; flex-basis: 0; min-width: 10px"
					aria-label={s.label}
					aria-pressed={isSelected}
					onclick={() => toggleSelect(s.account.id)}
					onmouseenter={() => (hoveredId = s.account.id)}
					onmouseleave={() => (hoveredId = null)}
					onfocus={() => (hoveredId = s.account.id)}
					onblur={() => (hoveredId = null)}
				>
					<span
						class={cn(
							'bg-muted relative flex h-full w-full overflow-hidden rounded-sm border transition-opacity',
							s.account.last_error
								? 'border-destructive'
								: isSelected || isActive
									? 'border-foreground'
									: 'border-foreground/20 group-hover:border-foreground/50',
							!s.account.enabled && 'stripe-disabled opacity-55'
						)}
					>
						<span class="bg-brand block h-full" style="width: {s.storedPct}%"></span>
						<span class="bg-other-usage block h-full" style="width: {s.otherPct}%"></span>
					</span>
				</button>
			{:else}
				<div
					class={cn(
						'bg-muted relative flex h-full overflow-hidden rounded-sm border',
						s.account.last_error ? 'border-destructive' : 'border-foreground/20',
						!s.account.enabled && 'stripe-disabled opacity-55'
					)}
					style="flex-grow: {s.weight}; flex-basis: 0; min-width: 6px"
					role="img"
					aria-label={s.label}
				>
					<span class="bg-brand block h-full" style="width: {s.storedPct}%"></span>
					<span class="bg-other-usage block h-full" style="width: {s.otherPct}%"></span>
				</div>
			{/if}
		{/each}
	</div>

	{#if activeSegment}
		{@const a = activeSegment.account}
		<div class="bg-muted/70 mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-md border px-3 py-2 text-xs">
			<div class="min-w-0 space-y-0.5">
				<div class="flex flex-wrap items-center gap-1.5">
					<span class="truncate font-medium text-foreground">{a.email}</span>
					{#if a.kind === 'local'}<Badge variant="outline">local test</Badge>{/if}
					{#if !a.enabled}<Badge variant="secondary">disabled</Badge>{/if}
					{#if a.last_error}<Badge variant="destructive">error</Badge>{/if}
				</div>
				<p class="text-muted-foreground tabular-nums">
					<span class="text-foreground font-medium">{bytes(a.stored_bytes)}</span> stored here
					· {bytes(Math.max(0, a.quota_used - a.stored_bytes))} other Drive
					· {activeSegment.free == null ? 'Unlimited free' : `${bytes(activeSegment.free)} free`}
					of {a.quota_total == null ? 'unlimited' : bytes(a.quota_total)}
				</p>
			</div>
			{#if selectedId}
				<button
					type="button"
					class="text-muted-foreground hover:text-foreground inline-flex size-7 items-center justify-center rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					onclick={() => (selectedId = null)}
					aria-label="Clear selected account"
				>
					<XIcon class="size-3.5" aria-hidden="true" />
				</button>
			{/if}
		</div>
	{/if}

	{#if showLabels}
		<div class="text-muted-foreground mt-2.5 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs">
			<span class="inline-flex items-center gap-1.5">
				<span class="bg-brand size-2.5 shrink-0 rounded-[2px]" aria-hidden="true"></span>
				Stored by gdrive-s3
			</span>
			<span class="inline-flex items-center gap-1.5">
				<span class="bg-other-usage size-2.5 shrink-0 rounded-[2px]" aria-hidden="true"></span>
				Other Drive files
			</span>
			<span class="inline-flex items-center gap-1.5">
				<span class="bg-muted border-foreground/25 size-2.5 shrink-0 rounded-[2px] border" aria-hidden="true"></span>
				Free
			</span>
			{#if canInspect}
				<span class="sm:ml-auto">Select a segment to inspect an account.</span>
			{/if}
		</div>
	{/if}
</div>
