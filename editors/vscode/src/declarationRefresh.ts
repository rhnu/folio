import { declarationProject } from './editorOptions';

interface Refresh {
  uri: string;
  project: string;
  /** Initial opens and project removal have no project generation to retry. */
  generation?: number | 'removed';
  state: 'queued' | 'notified' | 'reading' | 'waiting' | 'failed';
}

/** Project generations coalesce changes, but each open declaration completes independently. */
export class DeclarationRefresh {
  private readonly generations = new Map<string, number>();
  private readonly readyGenerations = new Map<string, number>();
  private readonly changed = new Set<string>();
  private readonly documents = new Map<string, Refresh>();

  request(project: string, generation: number): boolean {
    if (!project || !Number.isSafeInteger(generation) || generation < 0
      || generation <= (this.generations.get(project) ?? -1)) { return false; }
    this.generations.set(project, generation);
    this.invalidate(project);
    return true;
  }

  remove(project: string): void {
    this.generations.delete(project);
    this.readyGenerations.delete(project);
    // Fetch the unavailable snapshot once, even if the former request was still running.
    this.invalidate(project);
  }

  private invalidate(project: string): void {
    this.changed.add(project);
    for (const [uri, entry] of this.documents) {
      // Initial opens can be waiting for the first project publication itself.
      if (entry.project === project && (entry.generation !== undefined || !this.generations.has(project))) {
        this.documents.delete(uri);
      }
    }
  }

  /** A ready notification can arrive before or after the older request is cancelled. */
  ready(project: string, generation: number): boolean {
    this.readyGenerations.set(project, generation);
    let queued = false;
    for (const entry of this.documents.values()) {
      if (entry.project === project && entry.state === 'waiting'
        && typeof entry.generation === 'number' && generation > entry.generation) {
        entry.state = 'queued';
        queued = true;
      }
    }
    return queued;
  }

  /** Firing onDidChange only asks VS Code to start a read. Keep the request until it finishes. */
  notifications<T extends { toString(): string }>(open: Iterable<T>): T[] {
    const uris = [];
    for (const document of open) {
      const uri = document.toString();
      const project = declarationProject(uri);
      if (!project) { continue; }
      let entry = this.documents.get(uri);
      if (this.changed.has(project)) {
        entry = { uri, project, generation: this.generations.get(project) ?? 'removed', state: 'queued' };
        this.documents.set(uri, entry);
      }
      if (entry?.state !== 'queued') { continue; }
      entry.state = 'notified';
      uris.push(document);
    }
    this.changed.clear();
    return uris;
  }

  begin(uri: string): Refresh {
    const project = declarationProject(uri);
    if (!project) { throw new Error('Invalid Folio declaration URI.'); }
    const generation = this.documents.get(uri)?.generation;
    const entry: Refresh = {
      uri, project, state: 'reading',
      generation: typeof generation === 'number'
        ? Math.max(generation, this.readyGenerations.get(project) ?? -1) : generation,
    };
    // Identity also distinguishes concurrent reads and close/reopen of the same URI.
    this.documents.set(uri, entry);
    return entry;
  }

  complete(entry: Refresh): boolean {
    if (this.documents.get(entry.uri) !== entry) { return false; }
    this.documents.delete(entry.uri);
    return true;
  }

  fail(entry: Refresh, error: unknown, cancelled: boolean): 'cancel' | 'retry' | 'error' {
    if (this.documents.get(entry.uri) !== entry) { return 'cancel'; }
    if (cancelled || typeof entry.generation !== 'number') {
      this.documents.delete(entry.uri);
      return cancelled ? 'cancel' : 'error';
    }
    // LSP RequestCancelled from the server, with a live client cancellation token.
    if (!error || typeof error !== 'object' || !('code' in error) || error.code !== -32800) {
      entry.state = 'failed';
      return 'error';
    }
    if ((this.readyGenerations.get(entry.project) ?? -1) > entry.generation) {
      entry.state = 'queued';
      return 'retry';
    }
    entry.state = 'waiting';
    return 'cancel';
  }

  close(uri: string): void { this.documents.delete(uri); }

  reset(): void {
    this.generations.clear();
    this.readyGenerations.clear();
    this.changed.clear();
    this.documents.clear();
  }
}
