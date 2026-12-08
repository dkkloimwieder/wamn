import type { PendingPost, PostingRow } from "./data";

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function text(value: unknown): value is string {
  return typeof value === "string" && value.length > 0;
}

function integer(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= -2147483648 && value <= 2147483647;
}

function postingRow(row: unknown): row is PostingRow {
  return (
    record(row) &&
    text(row.id) &&
    integer(row.row_version) &&
    text(row.facility_id) &&
    text(row.uom_code) &&
    typeof row.quantity === "string" &&
    /^[+-]?\d+(\.\d+)?$/.test(row.quantity) &&
    text(row.location_number) &&
    text(row.status_name)
  );
}

function timestamp(value: unknown): boolean {
  if (!text(value) || !/^\d{4}-/.test(value)) return false;
  const date = new Date(value);
  return Number.isFinite(date.getTime()) && date.toISOString() === value;
}

export function savedPost(entry: unknown, userId: string, mount: string): PendingPost | undefined {
  if (
    !record(entry) ||
    entry.userId !== userId ||
    entry.mount !== mount ||
    !Array.isArray(entry.rows) ||
    entry.rows.length === 0 ||
    entry.rows.length > 100 ||
    !entry.rows.every(postingRow) ||
    !record(entry.posting) ||
    !record(entry.posting.item)
  )
    return;

  const { operation, item } = entry.posting;
  if (
    !text(item.request_id) ||
    !/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(item.request_id) ||
    !record(item.value)
  )
    return;
  const body = item.value;
  if (
    body.idempotency_key !== item.request_id ||
    !timestamp(body.occurred_at) ||
    (body.memo != null && typeof body.memo !== "string") ||
    (body.reason_id != null && !integer(body.reason_id)) ||
    !Array.isArray(body.line) ||
    body.line.length !== entry.rows.length
  )
    return;

  const rows = entry.rows;
  const first: unknown = body.line[0];
  if (
    !record(first) ||
    !body.line.every((line: unknown, index) => {
      const row = rows[index]!;
      return (
        record(line) &&
        line.inventory_id === row.id &&
        line.expected_row_version === row.row_version &&
        (operation !== "inventory.move" ||
          (text(line.dst_location_id) && line.dst_location_id === first.dst_location_id)) &&
        (operation !== "inventory.status_change" ||
          (integer(line.dst_status_id) && line.dst_status_id === first.dst_status_id))
      );
    })
  )
    return;

  switch (operation) {
    case "inventory.move":
      break;
    case "inventory.status_change":
      if (!integer(body.reason_id)) return;
      break;
    case "inventory.merge":
      if (rows.length < 2 || !rows.some((row) => row.id === body.dst_inventory_id)) return;
      break;
    default:
      return;
  }

  return entry as unknown as PendingPost;
}
