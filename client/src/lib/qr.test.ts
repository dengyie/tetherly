import { describe, expect, it } from "vitest";
import { encodeQrMatrix, qrMatrixToSvgPath, type QrMatrix } from "./qr";

function moduleAt(m: QrMatrix, r: number, c: number): boolean {
  return m.modules[r * m.size + c];
}

function expectFinderAt(m: QrMatrix, top: number, left: number): void {
  for (let dr = 0; dr < 7; dr += 1) {
    for (let dc = 0; dc < 7; dc += 1) {
      const isBorder = dr === 0 || dr === 6 || dc === 0 || dc === 6;
      const isCenter = dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4;
      expect(moduleAt(m, top + dr, left + dc)).toBe(isBorder || isCenter);
    }
  }
}

describe("qr generator (ISO/IEC 18004 Byte-mode, EC-M, V1-V10)", () => {
  it("returns null for empty or overlong strings", () => {
    expect(encodeQrMatrix("")).toBeNull();
    expect(encodeQrMatrix("a".repeat(214))).toBeNull();
    // Multibyte UTF-8 exceeding 213 bytes returns null
    expect(encodeQrMatrix("测".repeat(72))).toBeNull();
  });

  it("selects appropriate versions across V1..V8 and verifies structural invariants", () => {
    const samples: Array<{ text: string; expectedVersion: number }> = [
      { text: "12345678", expectedVersion: 1 }, // 8 bytes <= 14
      { text: "https://tetherly.local/1", expectedVersion: 2 }, // 24 bytes <= 26
      { text: "a".repeat(40), expectedVersion: 3 }, // 40 bytes <= 42
      { text: "a".repeat(60), expectedVersion: 4 }, // 60 bytes <= 62
      {
        text: "tetherly://pair?addrs=192.168.1.10,10.144.144.2&port=45717&pin=25170394&name=Work-PC",
        expectedVersion: 5, // 84 bytes -> fits V5 (max 84)
      },
      { text: "a".repeat(100), expectedVersion: 6 }, // 100 bytes <= 106
      { text: "a".repeat(120), expectedVersion: 7 }, // 120 bytes <= 122
      { text: "a".repeat(150), expectedVersion: 8 }, // 150 bytes <= 152
    ];

    for (const { text, expectedVersion } of samples) {
      const m = encodeQrMatrix(text);
      expect(m).not.toBeNull();
      if (!m) continue;
      expect(m.version).toBe(expectedVersion);
      expect(m.size).toBe(expectedVersion * 4 + 17);
      expect(m.modules).toHaveLength(m.size * m.size);

      // 3 finder corners (7x7)
      expectFinderAt(m, 0, 0);
      expectFinderAt(m, 0, m.size - 7);
      expectFinderAt(m, m.size - 7, 0);

      // Alternating timing rows/cols at index 6 between separators
      for (let i = 8; i < m.size - 8; i += 1) {
        expect(moduleAt(m, 6, i)).toBe(i % 2 === 0);
        expect(moduleAt(m, i, 6)).toBe(i % 2 === 0);
      }

      // Dark module at (4*version + 9, 8)
      expect(moduleAt(m, 4 * m.version + 9, 8)).toBe(true);
    }
  });

  it("supports V9 and V10 up to max 213 UTF-8 bytes and produces deterministic output", () => {
    const v10Max = "x".repeat(213);
    const a = encodeQrMatrix(v10Max);
    const b = encodeQrMatrix(v10Max);
    expect(a).not.toBeNull();
    expect(a?.version).toBe(10);
    expect(a?.size).toBe(57);
    expect(a).toEqual(b);

    const utf8Uri = "tetherly://pair?addrs=192.168.1.10&port=45717&pin=25170394&name=我的工作电脑";
    const m1 = encodeQrMatrix(utf8Uri);
    const m2 = encodeQrMatrix(utf8Uri);
    expect(m1).not.toBeNull();
    expect(m1).toEqual(m2);
  });

  it("renders valid SVG path and viewBox with quiet zone", () => {
    const m = encodeQrMatrix("tetherly://pair?addrs=192.168.1.10,10.144.144.2&port=45717&pin=25170394&name=Work-PC");
    expect(m).not.toBeNull();
    if (!m) return;

    const svgDefault = qrMatrixToSvgPath(m);
    expect(svgDefault.viewBoxSize).toBe(m.size + 8);
    expect(svgDefault.path.length).toBeGreaterThan(0);

    const darkCount = m.modules.filter(Boolean).length;
    const cmds = svgDefault.path.match(/M\d+ \d+h1v1h-1z/g) ?? [];
    expect(cmds).toHaveLength(darkCount);

    const svgCustom = qrMatrixToSvgPath(m, 2);
    expect(svgCustom.viewBoxSize).toBe(m.size + 4);
    expect(svgCustom.path).toContain("M2 2h1v1h-1z");
  });
});
