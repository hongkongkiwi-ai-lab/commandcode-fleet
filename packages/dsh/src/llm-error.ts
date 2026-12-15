import { LlmError } from '@deepseek-ai/dsh-llm'

/**
 * Construct a failure-flavoured LlmError. DSH 0.3 routes failures through
 * `LlmError.fromFailure`, while 0.2 only exposes the constructor; pick
 * whichever the running harness provides so one build serves both lines.
 */
export function llmFailure(message: string, code: string, status?: number): LlmError {
  const ctor = LlmError as unknown as {
    fromFailure?: (input: { message: string; code: string; status?: number }) => LlmError
  }
  if (typeof ctor.fromFailure === 'function') {
    return ctor.fromFailure({
      message,
      code,
      ...(status === undefined ? {} : { status }),
    })
  }
  return new LlmError(message, code, status === undefined ? undefined : { status })
}
