export class RustMeshError extends Error {
  override name = "RustMeshError";
  constructor(
    /** HTTP status, or `0` when the server did not answer. */
    readonly status: number,
    /** Stable code such as `email_taken`; see the API docs. */
    readonly code: string,
    message: string,
    /** Seconds to wait, when `code` is `rate_limited`. */
    readonly retryAfter?: number,
  ) {
    super(message);
  }
}
