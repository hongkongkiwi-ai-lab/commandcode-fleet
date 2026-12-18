/**
 * Sticky multi-account failover for the DSH Command Code provider.
 *
 * Accounts are drained one at a time: the active account is used until it hits
 * a quota window, rate limit, server error or permission/auth failure; then the
 * next healthy account takes over and stays current until it fails too. Quota
 * and disabled state persist in a small JSON file so a restart does not forget
 * an exhausted account.
 *
 * @module commandcode-fleet/failover
 */
import type { CommandCodeGoConnectionOptions } from './adapter.js';
/** One selectable account for a pooled provider route. */
export interface FailoverAccount {
    id: string;
    connection: CommandCodeGoConnectionOptions;
    resolveApiKey: () => Promise<string>;
}
/** What a failure means for the account that produced it. */
export interface FailoverClassification {
    kind: 'disable' | 'model-block' | 'quota' | 'cooldown';
    reason: string;
    until?: number;
    message: string;
}
/** Token usage reported by one streamed turn. */
export interface FailoverUsage {
    inputTokens?: number;
    outputTokens?: number;
    cacheReadTokens?: number;
    reasoningTokens?: number;
}
export interface FailoverPoolOptions {
    log?: (message: string) => void;
    statePath?: string;
}
/**
 * Classify an adapter error as an account-level failover. Returns undefined for
 * failures that are not account-specific (bad request, context overflow, abort,
 * image offload), which the adapter surfaces unchanged.
 */
export declare function classifyFailoverError(error: unknown, now?: number): FailoverClassification | undefined;
export declare class FailoverPool {
    private state;
    private readonly statePath;
    private readonly log;
    constructor(options?: FailoverPoolOptions);
    private load;
    private persist;
    private ensureIntegration;
    private ensureAccount;
    private health;
    /** Healthy accounts in sticky-drain order (current first, then wrap). */
    order(provider: string, modelID: string, accounts: readonly FailoverAccount[]): readonly FailoverAccount[];
    /** Record a classified failure; returns undefined when the error is not account-failover. */
    recordFailure(provider: string, modelID: string, accountID: string, error: unknown): FailoverClassification | undefined;
    recordSuccess(provider: string, accountID: string): void;
    recordUsage(provider: string, accountID: string, usage: FailoverUsage): void;
}
