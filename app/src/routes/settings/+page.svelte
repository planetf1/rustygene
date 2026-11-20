<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '#lib/api';

  type ConnectorInfo = {
    name: string;
    kind: string;
    enabled: boolean;
    requires_key: boolean;
    capabilities: string[];
    description: string;
  };

  type ConnectorConfigResponse = {
    path: string;
    familysearch_key_set: boolean;
    familysearch_key_source: 'env' | 'file' | 'none';
    wikitree_app_id_set: boolean;
    wikitree_app_id_source: 'env' | 'file' | 'none';
    freeuk_index: string | null;
    freeuk_index_source: 'env' | 'file' | 'none';
    disabled: string[];
    connectors: ConnectorInfo[];
  };

  let config: ConnectorConfigResponse | null = null;
  let loading = false;
  let saving = false;
  let error = '';
  let message = '';

  // Form fields. Empty key/path input = leave unchanged; tick "clear" to remove.
  let keyInput = '';
  let clearKey = false;
  let wikitreeInput = '';
  let clearWikitree = false;
  let freeukInput = '';
  let clearFreeuk = false;
  let disabledSelection = new Set<string>();

  async function load(): Promise<void> {
    loading = true;
    error = '';
    try {
      config = await api.get<ConnectorConfigResponse>('/api/v1/connectors/config');
      keyInput = '';
      clearKey = false;
      wikitreeInput = '';
      clearWikitree = false;
      freeukInput = config.freeuk_index ?? '';
      clearFreeuk = false;
      disabledSelection = new Set(config.disabled);
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      loading = false;
    }
  }

  function toggleDisabled(name: string): void {
    const next = new Set(disabledSelection);
    if (next.has(name)) {
      next.delete(name);
    } else {
      next.add(name);
    }
    disabledSelection = next;
  }

  async function save(): Promise<void> {
    saving = true;
    error = '';
    message = '';
    try {
      const body: Record<string, unknown> = { disabled: [...disabledSelection] };
      if (clearKey) {
        body.familysearch_key = null;
      } else if (keyInput.trim() !== '') {
        body.familysearch_key = keyInput.trim();
      }
      if (clearWikitree) {
        body.wikitree_app_id = null;
      } else if (wikitreeInput.trim() !== '') {
        body.wikitree_app_id = wikitreeInput.trim();
      }
      if (clearFreeuk) {
        body.freeuk_index = null;
      } else if (freeukInput.trim() !== '' && freeukInput.trim() !== (config?.freeuk_index ?? '')) {
        body.freeuk_index = freeukInput.trim();
      }
      config = await api.put<ConnectorConfigResponse>('/api/v1/connectors/config', body);
      keyInput = '';
      clearKey = false;
      wikitreeInput = '';
      clearWikitree = false;
      freeukInput = config.freeuk_index ?? '';
      clearFreeuk = false;
      message = 'Saved. Connectors reloaded.';
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = false;
    }
  }

  onMount(() => {
    void load();
  });
</script>

<main class="panel">
  <h1>Settings</h1>
  <p class="muted">
    External data-source connectors. API keys are stored in the config file
    (<code>{config?.path ?? '~/.rustygene/config.json'}</code>, owner-only permissions), never in the
    database, and are never returned by the API.
  </p>

  {#if error}<p class="error">{error}</p>{/if}
  {#if message}<p class="ok">{message}</p>{/if}

  <section class="cards">
    <h2>Connectors</h2>
    {#if loading}<p class="muted">Loading…</p>{/if}
    {#if config}
      <table>
        <thead>
          <tr><th>Name</th><th>Kind</th><th>Capabilities</th><th>Status</th><th>Disable</th></tr>
        </thead>
        <tbody>
          {#each config.connectors as c (c.name)}
            <tr class:disabled-row={!c.enabled}>
              <td><strong>{c.name}</strong><br /><span class="muted">{c.description}</span></td>
              <td>{c.kind}</td>
              <td>{c.capabilities.join(', ') || '—'}</td>
              <td>{c.enabled ? 'enabled' : 'disabled'}{c.requires_key ? ' (key required)' : ''}</td>
              <td>
                <label>
                  <input
                    type="checkbox"
                    checked={disabledSelection.has(c.name)}
                    on:change={() => toggleDisabled(c.name)}
                  />
                  off
                </label>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
  </section>

  <section class="cards">
    <h2>Connector credentials</h2>
    <div class="form-grid">
      <label>
        FamilySearch API key
        <span class="muted">
          {config?.familysearch_key_set
            ? `set (via ${config.familysearch_key_source}) — free key from developers.familysearch.org`
            : 'not set — free key from developers.familysearch.org'}
        </span>
        <input type="password" bind:value={keyInput} placeholder="paste new key to replace" autocomplete="off" />
      </label>
      <label class="checkbox-row">
        <input type="checkbox" bind:checked={clearKey} />
        clear stored key
      </label>

      <label>
        WikiTree app ID
        <span class="muted">
          {config?.wikitree_app_id_set
            ? `set (via ${config.wikitree_app_id_source}) — free registration at wikitree.com; read-only API needs no secret`
            : 'not set — free appId from wikitree.com (ordinary-people profiles, strong UK/US)'}
        </span>
        <input type="text" bind:value={wikitreeInput} placeholder="your appId" autocomplete="off" />
      </label>
      <label class="checkbox-row">
        <input type="checkbox" bind:checked={clearWikitree} />
        clear stored app ID
      </label>

      <label>
        FreeUK sidecar index path
        <span class="muted">
          {config?.freeuk_index
            ? `set (via ${config.freeuk_index_source}): ${config.freeuk_index}`
            : 'not set — build with rustygene-freeuk-ingest from FreeBMD/FreeCEN/FreeREG CSVs'}
        </span>
        <input type="text" bind:value={freeukInput} placeholder="/path/to/freeuk-index.db" />
      </label>
      <label class="checkbox-row">
        <input type="checkbox" bind:checked={clearFreeuk} />
        clear stored path
      </label>
    </div>
    <div class="actions">
      <button type="button" on:click={() => void save()} disabled={saving}>
        {saving ? 'Saving…' : 'Save settings'}
      </button>
      <button type="button" class="secondary" on:click={() => void load()} disabled={loading}>Reload</button>
    </div>
  </section>
</main>

<style>
  .muted {
    color: var(--text-muted, #888);
    font-size: 0.85em;
  }
  .ok {
    color: var(--ok, #2a7);
  }
  .error {
    color: var(--error, #c33);
  }
  table {
    border-collapse: collapse;
    width: 100%;
  }
  th,
  td {
    text-align: left;
    padding: 0.4rem 0.6rem;
    border-bottom: 1px solid var(--border, #ddd);
    vertical-align: top;
  }
  .disabled-row {
    opacity: 0.65;
  }
  .form-grid {
    display: grid;
    gap: 0.8rem;
    max-width: 34rem;
  }
  .form-grid label {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
  }
  .checkbox-row {
    flex-direction: row !important;
    align-items: center;
    gap: 0.5rem !important;
  }
  .actions {
    display: flex;
    gap: 0.6rem;
    margin-top: 1rem;
  }
</style>
