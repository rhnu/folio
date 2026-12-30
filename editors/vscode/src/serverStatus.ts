import { declarationProject } from './editorOptions';

/** Project readiness is independent of the transport connection state. */
export interface ServerStatus {
  project: string;
  manifest: string;
  package?: string;
  state: 'loading' | 'ready' | 'error';
  phase: string;
  message: string;
  completed?: number;
  total?: number;
  generation: number;
}

/** Unknown ownership allows the initial request to reach the server before its reply to didOpen. */
export class ServerStatusTracker {
  private readonly owners = new Map<string, { project: string | null; reason?: string }>();
  private readonly statuses = new Map<string, ServerStatus>();
  private retained = new Map<string, string>();

  /** A stop and the following start can both reset the connection. Keep only
   * paths for open declaration tabs, never readiness or a previous generation. */
  reset(declarations: Iterable<{ toString(): string }> = []): void {
    const retained = new Map<string, string>();
    for (const uri of declarations) {
      const id = declarationProject(uri.toString());
      if (!id) { continue; }
      const manifest = this.statuses.get(id)?.manifest ?? this.retained.get(id);
      if (manifest) { retained.set(id, manifest); }
    }
    this.retained = retained;
    this.owners.clear();
    this.statuses.clear();
  }

  get declarationManifests(): string[] { return [...this.retained.values()]; }

  forget(uri: string): void { this.owners.delete(uri); }

  remove(project: string): void {
    this.statuses.delete(project);
    this.retained.delete(project);
    for (const [uri, owner] of this.owners) {
      if (owner.project === project) { this.owners.delete(uri); }
    }
  }

  assign(uri: string, project: string | null, reason?: string): void {
    this.owners.set(uri, { project, reason: project === null ? reason : undefined });
  }

  reason(uri: string): string | undefined { return this.owners.get(uri)?.reason; }

  owner(uri: string): string | null | undefined {
    return declarationProject(uri) ?? this.owners.get(uri)?.project;
  }

  accept(value: unknown, onReady?: (project: string, generation: number) => void): value is ServerStatus {
    if (typeof value !== 'object' || value === null) { return false; }
    const update = value as ServerStatus;
    const previous = this.statuses.get(update.project);
    if (typeof update.project !== 'string' || !update.project
      || typeof update.manifest !== 'string' || !update.manifest.startsWith('file:')
      || (update.package !== undefined && typeof update.package !== 'string')
      || !['loading', 'ready', 'error'].includes(update.state)
      || typeof update.phase !== 'string' || typeof update.message !== 'string'
      || !Number.isSafeInteger(update.generation) || update.generation < 0
      || update.generation < (previous?.generation ?? 0)) {
      return false;
    }
    for (const count of [update.completed, update.total]) {
      if (count !== undefined && (!Number.isSafeInteger(count) || count < 0)) { return false; }
    }
    if (previous?.generation === update.generation && previous.state !== 'loading'
      && (update.state === 'loading' || previous.state === 'error'
        || (update.phase === 'checking' && previous.phase !== 'checking'))) {
      return false;
    }
    this.statuses.set(update.project, update);
    // Completion of target checks updates presentation without republishing semantics.
    if (update.state === 'ready' && (previous?.state !== 'ready' || previous.generation !== update.generation)) {
      onReady?.(update.project, update.generation);
    }
    return true;
  }

  status(uri: string): ServerStatus | undefined {
    const project = this.owner(uri);
    return project ? this.statuses.get(project) : undefined;
  }

  forManifest(matches: (uri: string) => boolean): ServerStatus | undefined {
    for (const status of this.statuses.values()) {
      if (matches(status.manifest)) { return status; }
    }
    return undefined;
  }

  deferAutomaticFeatures(uri: string): boolean {
    const owner = this.owner(uri);
    return owner === null || (owner !== undefined && this.statuses.get(owner)?.state === 'loading');
  }
}

export function statusLabel(current: ServerStatus): string {
  const count = current.completed !== undefined && current.total !== undefined
    ? ` (${current.completed}/${current.total})` : '';
  if (current.state === 'loading') {
    const title = current.phase === 'dependencies' ? 'Loading dependencies' : current.message;
    return `$(sync~spin) Folio ${title}${count}`;
  }
  if (current.state === 'error') { return '$(error) Folio load failed'; }
  if (current.phase === 'checking') { return '$(sync~spin) Folio checking'; }
  if (current.phase === 'issues') { return '$(warning) Folio problems'; }
  return '$(check) Folio';
}
