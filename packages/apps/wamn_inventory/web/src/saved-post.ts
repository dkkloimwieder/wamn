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
    text(row.quantity) &&
    text(row.location_number) &&
    text(row.status_name)
  );
}

function timestamp(value: unknown): boolean {
  if (!text(value) || !/^\d{4}-/.test(value)) return false;
  const date = new Date(value);
  return Number.isFinite(date.getTime()) && date.toISOString() === value;
}

function validPosting(operation: unknown, body: Record<string, unknown>, rows: readonly PostingRow[]): boolean {
  const lines = body.line;
  if (operation === "inventory.open") {
    return (
      rows.length === 0 &&
      integer(body.reason_id) &&
      Array.isArray(lines) &&
      lines.length > 0 &&
      lines.length <= 100 &&
      lines.every(
        (line: unknown) =>
          record(line) &&
          text(line.item_id) &&
          (line.item_revision_id == null || text(line.item_revision_id)) &&
          text(line.location_id) &&
          integer(line.type_id) &&
          integer(line.status_id) &&
          text(line.quantity),
      )
    );
  }
  if (operation === "inventory.split") {
    return (
      rows.length === 1 &&
      body.inventory_id === rows[0]!.id &&
      body.expected_row_version === rows[0]!.row_version &&
      text(body.split_quantity)
    );
  }
  if (!rows.length || !Array.isArray(lines) || lines.length !== rows.length) return false;
  const first: unknown = lines[0];
  if (
    !record(first) ||
    !lines.every((line: unknown, index) => {
      const row = rows[index]!;
      return (
        record(line) &&
        line.inventory_id === row.id &&
        line.expected_row_version === row.row_version &&
        (operation !== "inventory.move" ||
          (text(line.dst_location_id) && line.dst_location_id === first.dst_location_id)) &&
        (operation !== "inventory.status_change" ||
          (integer(line.dst_status_id) && line.dst_status_id === first.dst_status_id)) &&
        (operation !== "inventory.adjust" || text(line.target_quantity))
      );
    })
  ) return false;

  switch (operation) {
    case "inventory.move":
      return true;
    case "inventory.status_change":
    case "inventory.adjust":
      return integer(body.reason_id);
    case "inventory.merge":
      return rows.length >= 2 && rows.some((row) => row.id === body.dst_inventory_id);
    default:
      return false;
  }
}

export function savedPost(entry: unknown, userId: string, mount: string): PendingPost | undefined {
  if (
    !record(entry) ||
    entry.userId !== userId ||
    entry.mount !== mount ||
    !Array.isArray(entry.rows) ||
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
    !validPosting(operation, body, entry.rows)
  )
    return;

  return entry as unknown as PendingPost;
}
