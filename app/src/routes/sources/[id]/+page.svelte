<script lang="ts">
  import { goto } from '$app/navigation';
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import { addRecentItem } from '#lib/state.svelte';
  import { api } from '#lib/api';
  import BreadcrumbTrail from '#lib/components/BreadcrumbTrail.svelte';
  import EvidenceTracePanel from '#lib/components/EvidenceTracePanel.svelte';
  import NoteList from '#lib/components/NoteList.svelte';
  import RelatedRecordsGraph from '#lib/components/RelatedRecordsGraph.svelte';

  type Citation = {
    id: string;
    source_id: string;
    volume?: string | null;
    page?: string | null;
    folio?: string | null;
    entry?: string | null;
  };

  type SourceDetail = {
    id: string;
    title: string;
    author?: string | null;
    publication_info?: string | null;
    abbreviation?: string | null;
    repository_refs: Array<{ repository_id: string; call_number?: string | null; media_type?: string | null }>;
    // absent unless the API is called with ?include_citations=true
    citations?: Citation[] | null;
  };

  type ResearchLogEntry = {
    id: string;
    date: string;
    hypothesis: string;
    status: 'open' | 'working' | 'closed' | 'abandoned';
  };

  type Repository = {
    id: string;
    name: string;
  };

  let id = '';
  $: id = page.params.id ?? '';

  let loading = false;
  let saving = false;
  let deleting = false;
  let error = '';
  let detail: SourceDetail | null = null;
  let repositories: Repository[] = [];
  let editing = false;
  let backLabel = '';
  let backHref = '';
  let researchEntries: ResearchLogEntry[] = [];

  let title = '';
  let author = '';
  let publicationInfo = '';
  let abbreviation = '';
  let repositoryId = '';
  let callNumber = '';

  function repositoryName(repoId: string): string {
    return repositories.find((repo) => repo.id === repoId)?.name ?? repoId;
  }

  function readBackContext(): void {
    const from = page.url.searchParams.get('from') ?? '';
    const back = page.url.searchParams.get('back') ?? '';
    backLabel = from ? `← Back to ${from}` : '← Back';
    backHref = back;
  }

  function originHref(): string {
    return `/sources/${id}`;
  }

  function withNavContext(target: string): string {
    const current = `${page.url.pathname}${page.url.search}`;
    const sep = target.includes('?') ? '&' : '?';
    return `${target}${sep}from=${encodeURIComponent(detail?.title ?? 'source')}&back=${encodeURIComponent(current)}`;
  }

  function breadcrumbItems(): Array<{ label: string; href?: string }> {
    const items: Array<{ label: string; href?: string }> = [{ label: 'Sources', href: '/sources' }];
    if (backHref && backHref !== '/sources') {
      items.push({ label: backLabel.replace('← Back to ', ''), href: backHref });
    }
    items.push({ label: detail?.title ?? 'Source' });
    return items;
  }

  function relatedNodes(): Array<{ id: string; label: string; href: string; kind: 'person' | 'family' | 'event' | 'source' | 'citation' | 'repository' | 'media' | 'other' }> {
    if (!detail) {
      return [];
    }

    const repositoryNodes = detail.repository_refs.map((repo) => ({
      id: `repo-${repo.repository_id}`,
      label: repositoryName(repo.repository_id),
      href: withNavContext(`/repositories/${repo.repository_id}`),
      kind: 'repository' as const
    }));

    const citationNodes = (detail.citations ?? []).map((citation) => ({
      id: `citation-${citation.id}`,
      label: citation.page ? `${citation.id} (p.${citation.page})` : citation.id,
      href: withNavContext(`/citations/${citation.id}`),
      kind: 'citation' as const
    }));

    return [...repositoryNodes, ...citationNodes].slice(0, 16);
  }

  function citationRefs(): Array<{ citation_id?: string; source_id?: string; label?: string }> {
    return (detail?.citations ?? []).map((citation) => ({
      citation_id: citation.id,
      source_id: citation.source_id,
      label: citation.page ? `Citation p.${citation.page}` : 'Citation'
    }));
  }

  function seedFormFromDetail(): void {
    if (!detail) {
      return;
    }

    title = detail.title;
    author = detail.author ?? '';
    publicationInfo = detail.publication_info ?? '';
    abbreviation = detail.abbreviation ?? '';
    repositoryId = detail.repository_refs[0]?.repository_id ?? '';
    callNumber = detail.repository_refs[0]?.call_number ?? '';
  }

  async function loadDetail(): Promise<void> {
    loading = true;
    error = '';
    try {
      const [sourceDetail, repositoryRows] = await Promise.all([
        api.get<SourceDetail>(`/api/v1/sources/${id}?include_citations=true`),
        api.get<Repository[]>(`/api/v1/repositories?limit=500&offset=0`)
      ]);
      detail = sourceDetail;
      repositories = repositoryRows;
      seedFormFromDetail();

      try {
        researchEntries = await api.get<ResearchLogEntry[]>(
          `/api/v1/research-log?entity_type=source&entity_id=${id}&limit=200&offset=0`
        );
      } catch {
        researchEntries = [];
      }

      addRecentItem({
        entityType: 'source',
        id,
        displayName: sourceDetail.title
      });
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to load source detail';
    } finally {
      loading = false;
    }
  }

  async function save(): Promise<void> {
    if (!detail) {
      return;
    }

    const cleanTitle = title.trim();
    if (!cleanTitle) {
      error = 'Source title is required.';
      return;
    }

    saving = true;
    error = '';
    try {
      const repository_refs = repositoryId
        ? [
            {
              repository_id: repositoryId,
              call_number: callNumber.trim() || null,
              media_type: null
            }
          ]
        : [];

      await api.put(`/api/v1/sources/${id}`, {
        title: cleanTitle,
        author: author.trim() || null,
        publication_info: publicationInfo.trim() || null,
        abbreviation: abbreviation.trim() || null,
        repository_refs
      });

      editing = false;
      await loadDetail();
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to save source';
    } finally {
      saving = false;
    }
  }

  async function removeSource(): Promise<void> {
    const confirmed = confirm('Delete this source?');
    if (!confirmed) {
      return;
    }

    deleting = true;
    error = '';
    try {
      await api.del(`/api/v1/sources/${id}`);
      await goto('/sources');
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to delete source';
    } finally {
      deleting = false;
    }
  }

  onMount(() => {
    readBackContext();
    void loadDetail();
  });
</script>

{#if loading}
  <p>Loading source profile…</p>
{:else if error}
  <main class="panel">
    <h1>📚 Source profile</h1>
    <p class="error">{error}</p>
  </main>
{:else if detail}
  <main class="panel">
    <BreadcrumbTrail items={breadcrumbItems()} />

    {#if backHref}
      <button type="button" class="back-link" on:click={() => goto(backHref)}>{backLabel}</button>
    {/if}

    <header class="header">
      <div>
        <h1>{detail.title}</h1>
        <p>ID: <code>{detail.id}</code></p>
      </div>
      <div class="actions">
        <button type="button" class="secondary" on:click={() => (editing = !editing)}>{editing ? 'Close editor' : 'Edit source'}</button>
        <button type="button" class="danger" disabled={deleting} on:click={removeSource}>{deleting ? 'Removing…' : 'Remove source'}</button>
      </div>
    </header>

    <section>
      <RelatedRecordsGraph centerLabel={detail.title} nodes={relatedNodes()} />
    </section>

    {#if editing}
      <section class="form">
        <input bind:value={title} placeholder="Title" />
        <input bind:value={author} placeholder="Author" />
        <input bind:value={publicationInfo} placeholder="Publication info" />
        <input bind:value={abbreviation} placeholder="Abbreviation" />
        <select bind:value={repositoryId}>
          <option value="">No repository</option>
          {#each repositories as repository}
            <option value={repository.id}>{repository.name}</option>
          {/each}
        </select>
        <input bind:value={callNumber} placeholder="Call number" />
        <button type="button" on:click={save} disabled={saving}>{saving ? 'Saving…' : 'Save updates ✨'}</button>
      </section>
    {/if}

    <section>
      <h2>🏛️ Repository links</h2>
      {#if detail.repository_refs.length === 0}
        <p>No repositories linked yet.</p>
      {:else}
        <ul class="list">
          {#each detail.repository_refs as repoRef}
            <li>
              <button type="button" class="linkish" on:click={() => goto(withNavContext(`/repositories/${repoRef.repository_id}`))}>{repositoryName(repoRef.repository_id)}</button>
              {#if repoRef.call_number}
                <span class="muted">(call no. {repoRef.call_number})</span>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>

    <section>
      <h2>🧾 Citations</h2>
      <EvidenceTracePanel
        title="Citations that point to this source"
        refs={citationRefs()}
        fromLabel={detail.title}
        fromHref={originHref()}
      />
    </section>

    <section>
      <h2>🔎 Research log</h2>
      {#if researchEntries.length === 0}
        <p>No research entries linked to this source yet.</p>
      {:else}
        <ul class="list">
          {#each researchEntries as entry}
            <li>
              <button type="button" class="linkish" on:click={() => goto(`/research-log`)}>{entry.hypothesis}</button>
              <span class="muted">({entry.date.slice(0, 10)} • {entry.status})</span>
            </li>
          {/each}
        </ul>
      {/if}
      <button type="button" class="secondary" on:click={() => goto(`/research-log?entityType=source&query=${encodeURIComponent(id)}`)}>
        View in research log
      </button>
    </section>

    <section>
      <h2>📝 Notes</h2>
      <NoteList entityId={id} entityType="source" />
    </section>
  </main>
{/if}

<style>
  .panel {
    background: linear-gradient(180deg, #ffffff 0%, #fff9ff 100%);
    border: 1px solid var(--rg-border, #e8def8);
    border-radius: 1rem;
    padding: 1.25rem;
    display: flex;
    flex-direction: column;
    gap: 0.9rem;
  }

  .header {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 0.8rem;
  }

  .header h1,
  .header p {
    margin: 0;
  }

  .actions {
    display: flex;
    gap: 0.45rem;
  }

  section {
    border: 1px solid #efe6ff;
    border-radius: 0.85rem;
    padding: 0.85rem;
    background: #fffdff;
  }

  section h2 {
    margin-top: 0;
    color: #593ca8;
  }

  .form {
    border: 1px solid #dfd2f8;
    border-radius: 0.8rem;
    background: #fffdff;
    padding: 0.72rem;
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 0.5rem;
  }

  input,
  select {
    border: 1px solid #dfd2f8;
    border-radius: 0.7rem;
    padding: 0.5rem 0.62rem;
    font: inherit;
  }

  button {
    border: 0;
    border-radius: 0.7rem;
    background: #2563eb;
    color: #fff;
    padding: 0.4rem 0.65rem;
    cursor: pointer;
    width: fit-content;
  }

  .back-link {
    align-self: flex-start;
    background: transparent;
    border: 0;
    color: #4c1d95;
    padding: 0;
    cursor: pointer;
    font: inherit;
    text-decoration: underline;
    font-size: 0.85rem;
  }

  .secondary {
    background: #7258c7;
  }

  .danger {
    background: #d03165;
  }

  .list {
    margin: 0;
    padding-left: 1rem;
    display: flex;
    flex-direction: column;
    gap: 0.3rem;
  }

  .linkish {
    border: 0;
    background: transparent;
    color: #6a46dc;
    cursor: pointer;
    padding: 0;
    font: inherit;
    font-weight: 600;
    text-decoration: underline;
  }

  .muted {
    color: #6b6192;
    margin-left: 0.35rem;
  }

  .error {
    color: #b91c1c;
    margin: 0;
  }

  code {
    background: #f5efff;
    padding: 0.1rem 0.3rem;
    border-radius: 0.35rem;
  }
</style>
