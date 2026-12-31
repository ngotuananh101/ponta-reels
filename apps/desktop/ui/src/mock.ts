// Vite-only state for trying the editor without access to native files or AI.
import type { Project, Revision } from './state';
const projects = new Map<string, Project>();
const revisions = new Map<string, Revision[]>();
let softwareRenderingOnly = false;
export function mock(name: string, args: Record<string, unknown>) {
  const id = String(args.projectId ?? args.id);
  const history = revisions.get(id) ?? [];
  switch (name) {
    case 'list_projects': return [...projects.values()];
    case 'create_project': {
      const id = crypto.randomUUID(), currentRevisionId = crypto.randomUUID();
      projects.set(id, { id, currentRevisionId, name: String(args.name) });
      revisions.set(id, [{ id: currentRevisionId, createdAt: Date.now(), source: 'template', assets: {}, manifest: { files: [] }, files: { 'index.html': '<h1>Ponta Studio</h1>' } }]);
      return projects.get(id);
    }
    case 'get_project': return projects.get(id);
    case 'delete_project': projects.delete(id); revisions.delete(id); return;
    case 'rename_project': Object.assign(projects.get(id)!, { name: args.name }); return projects.get(id);
    case 'list_revisions': return history;
    case 'get_revision': return history.find(r => r.id === args.revisionId);
    case 'create_revision': {
      const revision = { ...history[0]!, id: crypto.randomUUID(), source: 'editor', createdAt: Date.now(), files: args.files as Revision['files'], assets: args.assets as Revision['assets'] };
      revisions.set(id, [revision, ...history]); projects.get(id)!.currentRevisionId = revision.id; return revision;
    }
    case 'preview_revision': return { url: 'about:blank' };
    case 'revoke_preview': return;
    case 'list_assets': case 'list_providers': case 'list_provider_choices': case 'list_ai_runs': case 'list_renders': return [];
    case 'set_software_rendering_only': softwareRenderingOnly = Boolean(args.value); return;
    case 'get_settings': return { softwareRenderingOnly };
    case 'get_machine_info': return { operatingSystem: null, architecture: '—', cpuModel: null, physicalCores: null, logicalCores: navigator.hardwareConcurrency ?? 0, memoryTotalBytes: 0, memoryAvailableBytes: 0, gpus: [], storage: null };
    default: throw { code: 'NO_RUNTIME', message: 'This action requires the desktop runtime.' };
  }
}
