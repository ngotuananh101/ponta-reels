import { z } from 'zod';
export const modelId = z.string().max(160).refine(value => !/\p{Cc}/u.test(value)).transform(value => value.trim()).pipe(z.string().min(1));
const prompt = z.string().min(1).max(8192).refine(value => !!value.trim() && !value.includes('\0') && Buffer.byteLength(value) <= 8192);
export const aiUsage = z.strictObject({ inputTokens: z.int().nonnegative().nullable(), outputTokens: z.int().nonnegative().nullable(),
  estimatedCostUsd: z.number().nonnegative().nullable(), durationMs: z.int().nonnegative().nullable() });
const taskFields = { model: modelId, deadlineMs: z.int().positive() };
const sourceText = z.string().max(512_000).refine(text => !text.includes('\0'));
const sourcePath = z.string().min(1).max(512);
export const agentTask = z.discriminatedUnion('kind', [z.strictObject({ kind: z.literal('probe'), ...taskFields }),
  z.strictObject({ kind: z.literal('edit'), ...taskFields, prompt, sources: z.record(sourcePath, sourceText) })]);
export type AgentTask = z.infer<typeof agentTask>;
export type SourceDelta = Record<string, string | null>;
export const agentResult = z.discriminatedUnion('ok', [
  z.strictObject({ ok: z.literal(true), delta: z.record(sourcePath, sourceText.nullable()).optional(), usage: aiUsage.nullable() }),
  z.strictObject({ ok: z.literal(false), code: z.enum(['ACTOR_FORBIDDEN', 'PROJECT_UNAVAILABLE', 'PROVIDER_CHANGED', 'INVALID_CANDIDATE', 'AGENT_FAILED', 'ATTEMPT_LOST', 'TIMEOUT']) })
]);
export type AgentResult = z.infer<typeof agentResult>;
export const aiWireBytes = 8 * 1024 * 1024;
export const aiCapability = z.string().regex(/^[A-Za-z0-9_-]{43}$/);
