<script lang="ts">
  import { goto } from '$app/navigation';
  import { onMount } from 'svelte';

  onMount(async () => {
    await goto('/persons', { replace: true, reset: false });
  });
</script>

<p>Redirecting to people…</p>
