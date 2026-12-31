import { describe, expect, it } from "vitest";
import {
  buildSideTreeBranches,
  buildTreeBranchPath,
  type MeasuredNodeBox,
  type Point2D,
} from "./treeGeometry";

/**
 * Parses an SVG path composed of M / L / Q / C commands and densely samples points
 * along every segment and bezier curve for geometric intersection checks.
 */
function sampleSvgPath(d: string, stepsPerSegment = 64): Point2D[] {
  const tokens = d.match(/[MLQC]|-?\d+(?:\.\d+)?/g);
  if (!tokens) return [];

  const points: Point2D[] = [];
  let i = 0;
  let cur: Point2D = { x: 0, y: 0 };

  const nextNum = (): number => {
    const val = Number(tokens[i]);
    i += 1;
    return val;
  };

  while (i < tokens.length) {
    const cmd = tokens[i];
    i += 1;

    if (cmd === "M") {
      cur = { x: nextNum(), y: nextNum() };
      points.push(cur);
    } else if (cmd === "L") {
      const end = { x: nextNum(), y: nextNum() };
      for (let s = 1; s <= stepsPerSegment; s += 1) {
        const t = s / stepsPerSegment;
        points.push({
          x: cur.x + (end.x - cur.x) * t,
          y: cur.y + (end.y - cur.y) * t,
        });
      }
      cur = end;
    } else if (cmd === "Q") {
      const ctrl = { x: nextNum(), y: nextNum() };
      const end = { x: nextNum(), y: nextNum() };
      for (let s = 1; s <= stepsPerSegment; s += 1) {
        const t = s / stepsPerSegment;
        const u = 1 - t;
        points.push({
          x: u * u * cur.x + 2 * u * t * ctrl.x + t * t * end.x,
          y: u * u * cur.y + 2 * u * t * ctrl.y + t * t * end.y,
        });
      }
      cur = end;
    } else if (cmd === "C") {
      const c1 = { x: nextNum(), y: nextNum() };
      const c2 = { x: nextNum(), y: nextNum() };
      const end = { x: nextNum(), y: nextNum() };
      for (let s = 1; s <= stepsPerSegment; s += 1) {
        const t = s / stepsPerSegment;
        const u = 1 - t;
        points.push({
          x:
            u * u * u * cur.x +
            3 * u * u * t * c1.x +
            3 * u * t * t * c2.x +
            t * t * t * end.x,
          y:
            u * u * u * cur.y +
            3 * u * u * t * c1.y +
            3 * u * t * t * c2.y +
            t * t * t * end.y,
        });
      }
      cur = end;
    } else {
      throw new Error(`Unsupported SVG command '${cmd}' in path: ${d}`);
    }
  }

  return points;
}

function pointHitsBox(pt: Point2D, box: MeasuredNodeBox, margin = 0): boolean {
  return (
    pt.x >= box.left - margin &&
    pt.x <= box.right + margin &&
    pt.y >= box.top - margin &&
    pt.y <= box.bottom + margin
  );
}

/**
 * Helper matching SpatialCanvas flex-wrap centered rows:
 * 132px card width, 24px gap-x-6, 130px card height, 36px gap-y-9.
 */
function makeCenteredRows(
  centerX: number,
  firstRowTop: number,
  rowCounts: number[],
  opts?: { cardWidth?: number; cardHeight?: number; gapX?: number; gapY?: number },
): MeasuredNodeBox[] {
  const cardWidth = opts?.cardWidth ?? 132;
  const cardHeight = opts?.cardHeight ?? 130;
  const gapX = opts?.gapX ?? 24;
  const gapY = opts?.gapY ?? 36;

  const boxes: MeasuredNodeBox[] = [];
  let rowTop = firstRowTop;

  rowCounts.forEach((count, r) => {
    const totalWidth = count * cardWidth + Math.max(0, count - 1) * gapX;
    const startX = centerX - totalWidth / 2;
    for (let c = 0; c < count; c += 1) {
      const left = startX + c * (cardWidth + gapX);
      const right = left + cardWidth;
      boxes.push({
        id: `r${r}-c${c}`,
        anchorX: left + cardWidth / 2,
        anchorY: rowTop,
        left,
        right,
        top: rowTop,
        bottom: rowTop + cardHeight,
      });
    }
    rowTop += cardHeight + gapY;
  });

  return boxes;
}

describe("treeGeometry", () => {
  it("returns empty map for empty node list and preserves Row-0 direct curves", () => {
    const hub = { x: 300, y: 200 };
    expect(buildSideTreeBranches(hub, []).size).toBe(0);

    const row0 = makeCenteredRows(300, 252, [3]);
    const paths = buildSideTreeBranches(hub, row0);
    expect(paths.size).toBe(3);

    for (const node of row0) {
      expect(paths.get(node.id)).toBe(
        buildTreeBranchPath(hub.x, hub.y, node.anchorX, node.anchorY),
      );
    }
  });

  it("4+4 grid (Windows KALI 8-device layout): uses central hub.x spine and inter-row bus with zero Row-0 overlap", () => {
    const hub = { x: 360, y: 200 };
    const boxes = makeCenteredRows(360, 252, [4, 4]);
    const row0 = boxes.slice(0, 4);
    const row1 = boxes.slice(4);

    const paths = buildSideTreeBranches(hub, boxes);
    expect(paths.size).toBe(8);

    const row0MaxBottom = Math.max(...row0.map((b) => b.bottom));
    const row1MinAnchorY = Math.min(...row1.map((b) => b.anchorY));

    for (const node of row1) {
      const d = paths.get(node.id);
      expect(d).toBeDefined();
      const pts = sampleSvgPath(d!);

      // Starts at hub, ends at target docking anchor
      expect(pts[0].x).toBeCloseTo(hub.x, 1);
      expect(pts[0].y).toBeCloseTo(hub.y, 1);
      expect(pts[pts.length - 1].x).toBeCloseTo(node.anchorX, 1);
      expect(pts[pts.length - 1].y).toBeCloseTo(node.anchorY, 1);

      // Passes straight down the central hub.x spine through Row-0's vertical band
      const row0BandPts = pts.filter((p) => p.y > row0[0].top && p.y < row0MaxBottom);
      expect(row0BandPts.length).toBeGreaterThan(5);
      for (const pt of row0BandPts) {
        expect(Math.abs(pt.x - hub.x)).toBeLessThan(0.5);
      }

      // Contains horizontal bus segment strictly in the inter-row gap
      const busPts = pts.filter(
        (p) =>
          p.y > row0MaxBottom + 2 &&
          p.y < row1MinAnchorY - 2 &&
          Math.abs(p.x - hub.x) > 16 &&
          Math.abs(p.x - node.anchorX) > 16,
      );
      expect(busPts.length).toBeGreaterThan(5);

      // ZERO intersection with any Row-0 bounding box (even with 3px clearance)
      for (const upper of row0) {
        const hit = pts.find((p) => pointHitsBox(p, upper, 3));
        expect(hit, `Branch ${node.id} intersected Row-0 box ${upper.id}`).toBeUndefined();
      }

      // ZERO intersection with any sibling Row-1 box
      for (const sibling of row1) {
        if (sibling.id === node.id) continue;
        const hit = pts.find((p) => pointHitsBox(p, sibling, 1));
        expect(hit, `Branch ${node.id} intersected Row-1 sibling ${sibling.id}`).toBeUndefined();
      }
    }
  });

  it("3+2 grid (macOS 5-device layout): routes through symmetric inter-column corridors with zero Row-0 overlap", () => {
    const hub = { x: 300, y: 200 };
    const boxes = makeCenteredRows(300, 252, [3, 2]);
    const row0 = boxes.slice(0, 3);
    const row1 = boxes.slice(3);

    const leftGapX = (row0[0].right + row0[1].left) / 2;
    const rightGapX = (row0[1].right + row0[2].left) / 2;
    const row0MaxBottom = Math.max(...row0.map((b) => b.bottom));

    const paths = buildSideTreeBranches(hub, boxes);
    expect(paths.size).toBe(5);

    const expectedSpines = [leftGapX, rightGapX];
    row1.forEach((node, idx) => {
      const d = paths.get(node.id);
      expect(d).toBeDefined();
      const pts = sampleSvgPath(d!);

      expect(pts[0].x).toBeCloseTo(hub.x, 1);
      expect(pts[0].y).toBeCloseTo(hub.y, 1);
      expect(pts[pts.length - 1].x).toBeCloseTo(node.anchorX, 1);
      expect(pts[pts.length - 1].y).toBeCloseTo(node.anchorY, 1);

      // Vertical spine passes cleanly down the respective inter-column gap
      const row0BandPts = pts.filter((p) => p.y > row0[0].top && p.y < row0MaxBottom);
      expect(row0BandPts.length).toBeGreaterThan(5);
      for (const pt of row0BandPts) {
        expect(Math.abs(pt.x - expectedSpines[idx])).toBeLessThan(0.5);
      }

      // ZERO intersection with any Row-0 bounding box (even with 3px clearance)
      for (const upper of row0) {
        const hit = pts.find((p) => pointHitsBox(p, upper, 3));
        expect(hit, `Branch ${node.id} intersected Row-0 box ${upper.id}`).toBeUndefined();
      }
    });
  });

  it("1-column vertical stack: falls back to guaranteed-clear outer gutter with zero upper-row overlap", () => {
    const hub = { x: 200, y: 200 };
    const boxes = makeCenteredRows(200, 252, [1, 1, 1]);
    const paths = buildSideTreeBranches(hub, boxes);
    expect(paths.size).toBe(3);

    const expectedLeftGutter = boxes[0].left - 20;
    const expectedRightGutter = boxes[0].right + 20;

    for (let r = 1; r < boxes.length; r += 1) {
      const node = boxes[r];
      const upperBoxes = boxes.slice(0, r);
      const d = paths.get(node.id);
      expect(d).toBeDefined();
      const pts = sampleSvgPath(d!);

      expect(pts[0].x).toBeCloseTo(hub.x, 1);
      expect(pts[0].y).toBeCloseTo(hub.y, 1);
      expect(pts[pts.length - 1].x).toBeCloseTo(node.anchorX, 1);
      expect(pts[pts.length - 1].y).toBeCloseTo(node.anchorY, 1);

      // Spine must travel down one of the outer gutters across every upper row
      const upperBandPts = pts.filter(
        (p) => p.y > upperBoxes[0].top && p.y < upperBoxes[upperBoxes.length - 1].bottom,
      );
      expect(upperBandPts.length).toBeGreaterThan(5);
      for (const pt of upperBandPts) {
        const onLeftGutter = Math.abs(pt.x - expectedLeftGutter) < 0.5;
        const onRightGutter = Math.abs(pt.x - expectedRightGutter) < 0.5;
        expect(onLeftGutter || onRightGutter).toBe(true);
      }

      for (const upper of upperBoxes) {
        const hit = pts.find((p) => pointHitsBox(p, upper, 3));
        expect(hit, `Branch ${node.id} intersected upper box ${upper.id}`).toBeUndefined();
      }
    }
  });

  it("3-row grids (4+4+2 and staggered 3+2+2): clears ALL upper rows without clipping any box", () => {
    const hub = { x: 360, y: 200 };

    for (const layout of [
      [4, 4, 2],
      [3, 2, 2],
    ]) {
      const boxes = makeCenteredRows(360, 252, layout);
      const paths = buildSideTreeBranches(hub, boxes);
      expect(paths.size).toBe(boxes.length);

      let offset = layout[0];
      for (let r = 1; r < layout.length; r += 1) {
        const upperBoxes = boxes.slice(0, offset);
        const curRow = boxes.slice(offset, offset + layout[r]);
        offset += layout[r];

        for (const node of curRow) {
          const d = paths.get(node.id);
          expect(d).toBeDefined();
          const pts = sampleSvgPath(d!);

          for (const upper of upperBoxes) {
            const hit = pts.find((p) => pointHitsBox(p, upper, 3));
            expect(
              hit,
              `Layout ${layout.join("+")} branch ${node.id} intersected upper box ${upper.id}`,
            ).toBeUndefined();
          }
        }
      }
    }
  });
});
