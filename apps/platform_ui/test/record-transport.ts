import { createTransport } from "@wamn/web-runtime";

/** Send the bearer token that the live test receives. */
export function fetchWithBearer(credential: string | undefined): typeof fetch {
  return (input, init) => {
    if (credential === undefined) return fetch(input, init);
    const request = new Request(input, init);
    request.headers.set("authorization", `Bearer ${credential}`);
    return fetch(request);
  };
}

/** Record the HTTP response so tests can compare its fields with the control result. */
export function recordTransport(baseUrl: string, credential: string | undefined) {
  let body: Array<{ value: Record<string, unknown> }> = [];
  const send = fetchWithBearer(credential);
  const transport = createTransport({
    baseUrl,
    fetch: async (...args) => {
      const response = await send(...args);
      body = await response.clone().json();
      return response;
    },
  });
  return { transport, value: () => body[0]!.value };
}
