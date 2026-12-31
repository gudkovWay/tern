// Crisp 12x12 pixel-art `>_` terminal icon scaled 2x nearest-neighbor to 24x24
// for Astra v3 §5 Home Action Center (`ID 1`, 16,26,24,24, 4-bit level 15 on 0).

export const TERMINAL_ICON_BASE = 12;
export const TERMINAL_ICON_SIZE = 24;

// 12x12 glyph: rounded terminal frame with crisp `>_` prompt inside.
const TERMINAL_BITMAP_12: readonly string[] = [
   '............',
   '.##########.',
   '#..........#',
   '#.##.......#',
   '#..##......#',
   '#...##.....#',
   '#..##......#',
   '#.##.......#',
   '#.....####.#',
   '#..........#',
   '.##########.',
   '............',
];

let cachedLevels: Uint8Array | null = null;
let cachedPng: Uint8Array | null = null;
let cachedGray4: Uint8Array | null = null;

export function getTerminalIconLevels(): Uint8Array {
   if (cachedLevels) return cachedLevels;
   const levels = new Uint8Array(TERMINAL_ICON_SIZE * TERMINAL_ICON_SIZE);
   for (let y = 0; y < TERMINAL_ICON_BASE; y++) {
      const row = TERMINAL_BITMAP_12[y]!;
      for (let x = 0; x < TERMINAL_ICON_BASE; x++) {
         const level = row[x] === '#' ? 15 : 0;
         if (level === 0) continue;
         const dy = y * 2;
         const dx = x * 2;
         levels[dy * TERMINAL_ICON_SIZE + dx] = level;
         levels[dy * TERMINAL_ICON_SIZE + dx + 1] = level;
         levels[(dy + 1) * TERMINAL_ICON_SIZE + dx] = level;
         levels[(dy + 1) * TERMINAL_ICON_SIZE + dx + 1] = level;
      }
   }
   cachedLevels = levels;
   return levels;
}

export function getTerminalIconBitmap12(): readonly string[] {
   return TERMINAL_BITMAP_12;
}

export function buildTerminalIconPng(encodeGrayscalePng: (levels: Uint8Array, w: number, h: number) => Uint8Array): Uint8Array {
   if (!cachedPng) {
      cachedPng = encodeGrayscalePng(getTerminalIconLevels(), TERMINAL_ICON_SIZE, TERMINAL_ICON_SIZE);
   }
   return cachedPng;
}

export function buildTerminalIconGray4(packGray4: (levels: Uint8Array) => Uint8Array): Uint8Array {
   if (!cachedGray4) {
      cachedGray4 = packGray4(getTerminalIconLevels());
   }
   return cachedGray4;
}
