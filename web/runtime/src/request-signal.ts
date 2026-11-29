const REQUEST_TIMEOUT_MS = 30_000;

/** Set a request deadline and keep any cancellation from the caller. */
export function requestSignal(caller?: AbortSignal): AbortSignal {
  const timeout = AbortSignal.timeout(REQUEST_TIMEOUT_MS);
  return caller === undefined ? timeout : AbortSignal.any([caller, timeout]);
}
