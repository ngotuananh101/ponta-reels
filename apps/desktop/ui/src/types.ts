export type ProviderKind = 'claude_api' | 'anthropic_gateway';
export type ProviderField = 'label' | 'kind' | 'model' | 'secret' | 'baseUrl' | 'authHeader';
export type ProviderFieldErrors = Partial<Record<ProviderField, string>>;
export interface ProviderChoice { id: string; label: string; kind: ProviderKind; model: string; recipient: string; configVersion: number; isDefault: boolean }
export interface ProviderSettings extends ProviderChoice { enabled: boolean; verified: boolean; baseUrl: string | null; authHeader: 'bearer' | 'x-api-key'; lastTestCode: string | null }
export interface ProbeFailure { code: string; upstream?: { status: number; message?: string } }
export type ProbeStatus = { verified: true; code: 'VERIFIED' } | ({ verified: false } & ProbeFailure);
export interface SourceChange { path: string; before: string | null; after: string | null }
export interface AiRunView {
  id: string; baseRevisionId: string; provider: ProviderChoice; prompt: string; state: string; phase: string; sequence: number;
  candidateId: string | null; appliedRevisionId: string | null; errorCode: string | null;
  usage: { inputTokens: number | null; outputTokens: number | null; estimatedCostUsd: number | null } | null;
}
