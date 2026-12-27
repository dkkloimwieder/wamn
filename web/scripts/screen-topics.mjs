export function operationReference(operationId) {
  return operationId.slice(0, operationId.lastIndexOf("@"));
}

export function screenTopics(compiled = {}) {
  const operations = {};
  for (const [name, { operation }] of Object.entries(compiled)) {
    if (operation.type === "screen_topic") {
      operations[name] = { reference: operationReference(operation.operation) };
    }
  }
  return operations;
}
