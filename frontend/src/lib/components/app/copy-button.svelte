<script lang="ts">
	import { copy } from '#lib/format.js';
	import { Button, type ButtonSize, type ButtonVariant } from '#lib/components/ui/button/index.js';
	import CheckIcon from '@lucide/svelte/icons/check';
	import CopyIcon from '@lucide/svelte/icons/copy';
	import { toast } from 'svelte-sonner';

	let {
		value,
		label = 'Value',
		buttonLabel = 'Copy',
		iconOnly = false,
		variant = 'outline',
		size = 'sm',
		class: className = ''
	}: {
		value: string;
		label?: string;
		buttonLabel?: string;
		iconOnly?: boolean;
		variant?: ButtonVariant;
		size?: ButtonSize;
		class?: string;
	} = $props();

	let copied = $state(false);
	let timer: ReturnType<typeof setTimeout> | undefined;

	async function handleCopy() {
		const ok = await copy(value);
		if (ok) {
			copied = true;
			clearTimeout(timer);
			timer = setTimeout(() => (copied = false), 1800);
			toast.success(`${label} copied`);
		} else {
			toast.error('Clipboard is not available here. Select the text manually.');
		}
	}
</script>

<Button
	{variant}
	size={iconOnly ? 'icon-sm' : size}
	class={className}
	onclick={handleCopy}
	aria-label={copied ? `${label} copied` : `Copy ${label.toLowerCase()}`}
>
	{#if copied}
		<CheckIcon class="text-brand size-3.5" aria-hidden="true" />
		{#if !iconOnly}<span>Copied</span>{/if}
	{:else}
		<CopyIcon class="size-3.5" aria-hidden="true" />
		{#if !iconOnly}<span>{buttonLabel}</span>{/if}
	{/if}
</Button>
