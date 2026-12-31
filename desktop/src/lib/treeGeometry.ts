export interface MeasuredNodeBox {
  id: string;
  anchorX: number;
  anchorY: number;
  left: number;
  right: number;
  top: number;
  bottom: number;
}

export interface Point2D {
  x: number;
  y: number;
}

const ROW_Y_TOLERANCE_PX = 28;
const CORRIDOR_BOX_PADDING_PX = 8;
const OUTER_GUTTER_OFFSET_PX = 20;
const MAX_CORNER_RADIUS_PX = 14;

function fmt(n: number): string {
  return n.toFixed(1);
}

function clamp(value: number, min: number, max: number): number {
  if (max < min) return min;
  return Math.min(max, Math.max(min, value));
}

/**
 * Silky Row-0 cubic bezier curve from host hub down to a device's top anchor dot.
 */
export function buildTreeBranchPath(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
): string {
  const dx = x2 - x1;
  const dy = Math.max(24, y2 - y1);
  if (Math.abs(dx) < 3) {
    return `M ${fmt(x1)} ${fmt(y1)} L ${fmt(x2)} ${fmt(y2)}`;
  }
  const trunkY = y1 + Math.min(20, dy * 0.22);
  const ctrlY = trunkY + (y2 - trunkY) * 0.56;
  return `M ${fmt(x1)} ${fmt(y1)} L ${fmt(x1)} ${fmt(trunkY)} C ${fmt(x1)} ${fmt(ctrlY)}, ${fmt(x2)} ${fmt(ctrlY)}, ${fmt(x2)} ${fmt(y2)}`;
}

function isXClearOfBoxes(
  x: number,
  boxes: readonly MeasuredNodeBox[],
  padding = CORRIDOR_BOX_PADDING_PX,
): boolean {
  for (const box of boxes) {
    if (x >= box.left - padding && x <= box.right + padding) {
      return false;
    }
  }
  return true;
}

function groupIntoVisualRows(nodes: readonly MeasuredNodeBox[]): MeasuredNodeBox[][] {
  const sorted = [...nodes].sort((a, b) => a.anchorY - b.anchorY || a.anchorX - b.anchorX);
  const rows: Array<{ baselineY: number; items: MeasuredNodeBox[] }> = [];

  for (const node of sorted) {
    const last = rows[rows.length - 1];
    if (!last || Math.abs(node.anchorY - last.baselineY) > ROW_Y_TOLERANCE_PX) {
      rows.push({ baselineY: node.anchorY, items: [node] });
    } else {
      last.items.push(node);
    }
  }

  return rows.map((row) =>
    row.items.sort((a, b) => a.anchorX - b.anchorX || a.id.localeCompare(b.id)),
  );
}

function collectClearInterColumnGaps(
  upperRows: readonly (readonly MeasuredNodeBox[])[],
  upperBoxes: readonly MeasuredNodeBox[],
): number[] {
  const gaps: number[] = [];

  for (const row of upperRows) {
    for (let i = 0; i + 1 < row.length; i += 1) {
      const leftBox = row[i];
      const rightBox = row[i + 1];
      if (rightBox.left <= leftBox.right) continue;
      const midX = (leftBox.right + rightBox.left) / 2;
      if (!isXClearOfBoxes(midX, upperBoxes)) continue;
      if (!gaps.some((existing) => Math.abs(existing - midX) < 1)) {
        gaps.push(midX);
      }
    }
  }

  gaps.sort((a, b) => a - b);
  return gaps;
}

function pickClosestCorridor(
  candidates: readonly number[],
  targetX: number,
  hubX: number,
): number {
  let best = candidates[0];
  let bestDistTarget = Math.abs(best - targetX);
  let bestDistHub = Math.abs(best - hubX);

  for (let i = 1; i < candidates.length; i += 1) {
    const candidate = candidates[i];
    const distTarget = Math.abs(candidate - targetX);
    const distHub = Math.abs(candidate - hubX);
    if (
      distTarget < bestDistTarget - 0.5 ||
      (Math.abs(distTarget - bestDistTarget) <= 0.5 && distHub < bestDistHub - 0.5)
    ) {
      best = candidate;
      bestDistTarget = distTarget;
      bestDistHub = distHub;
    }
  }

  return best;
}

function computeBusY(prevRowMaxBottom: number, curRowMinAnchorY: number): number {
  const gap = curRowMinAnchorY - prevRowMaxBottom;
  if (gap <= 2) {
    return curRowMinAnchorY - Math.max(4, Math.abs(gap) * 0.5);
  }
  const raw = prevRowMaxBottom + gap * 0.54;
  if (gap >= 14) {
    return clamp(raw, prevRowMaxBottom + 6, curRowMinAnchorY - 8);
  }
  return clamp(raw, prevRowMaxBottom + 1, curRowMinAnchorY - 1);
}

function buildMultiRowBranchPath(
  hub: Point2D,
  node: MeasuredNodeBox,
  spineX: number,
  upperMinTop: number,
  prevRowMaxBottom: number,
  busY: number,
): string {
  const segments: string[] = [`M ${fmt(hub.x)} ${fmt(hub.y)}`];

  // Keep the entry curve from hub -> spineX strictly above every upper-row card.
  const entryY =
    upperMinTop > hub.y + 8
      ? Math.max(hub.y + 8, upperMinTop - 4)
      : Math.min(busY, hub.y + Math.max(4, (busY - hub.y) * 0.25));

  const spineAlignedWithHub = Math.abs(spineX - hub.x) < 1;
  if (!spineAlignedWithHub) {
    const entryDy = Math.max(8, entryY - hub.y);
    const trunkY = hub.y + Math.min(16, entryDy * 0.22);
    const ctrlY = trunkY + (entryY - trunkY) * 0.56;
    segments.push(
      `L ${fmt(hub.x)} ${fmt(trunkY)}`,
      `C ${fmt(hub.x)} ${fmt(ctrlY)}, ${fmt(spineX)} ${fmt(ctrlY)}, ${fmt(spineX)} ${fmt(entryY)}`,
    );
  }

  const dx = node.anchorX - spineX;
  const absDx = Math.abs(dx);

  // If the target anchor sits directly beneath the clear spine, drop straight in.
  if (absDx < 4) {
    if (absDx < 0.5) {
      segments.push(`L ${fmt(node.anchorX)} ${fmt(node.anchorY)}`);
    } else {
      const midY = busY + (node.anchorY - busY) * 0.5;
      segments.push(
        `L ${fmt(spineX)} ${fmt(busY)}`,
        `C ${fmt(spineX)} ${fmt(midY)}, ${fmt(node.anchorX)} ${fmt(midY)}, ${fmt(node.anchorX)} ${fmt(node.anchorY)}`,
      );
    }
    return segments.join(" ");
  }

  const dir = dx > 0 ? 1 : -1;
  const spineStartY = spineAlignedWithHub ? hub.y : entryY;
  const aboveBusClearance = Math.max(0, busY - prevRowMaxBottom - 1);
  const verticalRunRoom = Math.max(0, busY - spineStartY);
  const belowBusHalf = Math.max(0, (node.anchorY - busY) / 2);

  const r = Math.min(
    MAX_CORNER_RADIUS_PX,
    absDx / 2,
    belowBusHalf,
    aboveBusClearance,
    verticalRunRoom,
  );

  if (r < 1) {
    segments.push(
      `L ${fmt(spineX)} ${fmt(busY)}`,
      `L ${fmt(node.anchorX)} ${fmt(busY)}`,
      `L ${fmt(node.anchorX)} ${fmt(node.anchorY)}`,
    );
    return segments.join(" ");
  }

  const turnInY = busY - r;
  const turnOutX = spineX + dir * r;
  const dropInX = node.anchorX - dir * r;
  const dropOutY = busY + r;

  segments.push(
    `L ${fmt(spineX)} ${fmt(turnInY)}`,
    `Q ${fmt(spineX)} ${fmt(busY)}, ${fmt(turnOutX)} ${fmt(busY)}`,
    `L ${fmt(dropInX)} ${fmt(busY)}`,
    `Q ${fmt(node.anchorX)} ${fmt(busY)}, ${fmt(node.anchorX)} ${fmt(dropOutY)}`,
    `L ${fmt(node.anchorX)} ${fmt(node.anchorY)}`,
  );

  return segments.join(" ");
}

/**
 * Computes non-overlapping SVG tree branch paths from a host hub to one or more
 * wrapped rows of USB device cards.
 *
 * - Row 0 uses silky direct cubic bezier branches.
 * - Row r >= 1 routes through clear vertical spine corridors (preferring a clear
 *   central `hub.x` trunk, then clear inter-column gaps, then outer gutters) into
 *   a horizontal inter-row bus channel strictly between Row r-1 and Row r.
 */
export function buildSideTreeBranches(
  hub: Point2D,
  nodes: readonly MeasuredNodeBox[],
): Map<string, string> {
  const result = new Map<string, string>();
  if (nodes.length === 0) return result;

  const rows = groupIntoVisualRows(nodes);

  // Row 0: direct silky cubic bezier from hub to each Row-0 anchor.
  for (const node of rows[0]) {
    result.set(node.id, buildTreeBranchPath(hub.x, hub.y, node.anchorX, node.anchorY));
  }

  // Row r >= 1: clear vertical spine -> horizontal inter-row bus -> smooth drop into anchor.
  for (let r = 1; r < rows.length; r += 1) {
    const upperRows = rows.slice(0, r);
    const upperBoxes = upperRows.flat();
    const prevRow = rows[r - 1];
    const curRow = rows[r];

    const prevRowMaxBottom = Math.max(...prevRow.map((b) => b.bottom));
    const curRowMinAnchorY = Math.min(...curRow.map((b) => b.anchorY));
    const upperMinTop = Math.min(...upperBoxes.map((b) => Math.min(b.top, b.anchorY)));
    const busY = computeBusY(prevRowMaxBottom, curRowMinAnchorY);

    const hubClear = isXClearOfBoxes(hub.x, upperBoxes);
    const interColumnGaps = hubClear ? [] : collectClearInterColumnGaps(upperRows, upperBoxes);

    const minUpperLeft = Math.min(...upperBoxes.map((b) => b.left));
    const maxUpperRight = Math.max(...upperBoxes.map((b) => b.right));
    const outerGutters = [
      minUpperLeft - OUTER_GUTTER_OFFSET_PX,
      maxUpperRight + OUTER_GUTTER_OFFSET_PX,
    ];

    for (const node of curRow) {
      let spineX: number;
      if (hubClear) {
        spineX = hub.x;
      } else if (interColumnGaps.length > 0) {
        spineX = pickClosestCorridor(interColumnGaps, node.anchorX, hub.x);
      } else {
        spineX = pickClosestCorridor(outerGutters, node.anchorX, hub.x);
      }

      result.set(
        node.id,
        buildMultiRowBranchPath(hub, node, spineX, upperMinTop, prevRowMaxBottom, busY),
      );
    }
  }

  return result;
}
