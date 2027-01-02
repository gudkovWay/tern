import type { InputSource } from './protocol';

import manifest from '../app.json';

export const BUILD_REV = manifest.version;
export const SDK_VER = '0.0.16';
export const DEFAULT_TRACE_CAPACITY = 256;
export const DEFAULT_TRACE_FLUSH_BATCH = 16;
export const DEFAULT_TRACE_FLUSH_MAX_BYTES = 6144;

export type TraceEnvelope =
   | 'sys'
   | 'text'
   | 'list'
   | 'menu'
   | 'audio'
   | 'lifecycle'
   | 'gesture'
   | 'frame'
   | 'ptt';

export type TraceStateFlags = {
   mounted: boolean;
   overlay: boolean;
   bg: boolean;
   worn: boolean;
   bridgeReady: boolean;
   writing: boolean;
   acting: boolean;
};

export type TraceEntry = {
   tsMonoMs: number;
   buildRev: string;
   sdkVer: string;
   rawEnvelope: TraceEnvelope;
   eventType: string | number | null;
   source: InputSource | 'system';
   cid: number | null;
   stateFlags: TraceStateFlags;
   commandId: string | null;
   screen: string | null;
   focusId: string | null;
   rev: number | null;
   epoch: number | null;
   dropReason: string | null;
   resultStatus: string | null;
   ackMs: number | null;
   lensMs: number | null;
};

export type TraceInput = {
   rawEnvelope: TraceEnvelope;
   eventType?: string | number | null;
   source?: InputSource | 'system';
   cid?: number | null;
   stateFlags: TraceStateFlags;
   commandId?: string | null;
   screen?: string | null;
   focusId?: string | null;
   rev?: number | null;
   epoch?: number | null;
   dropReason?: string | null;
   resultStatus?: string | null;
   ackMs?: number | null;
   lensMs?: number | null;
};

// Restrict free-form string tokens so PII (chat titles, message text, bearer tokens)
// can never leak into the 1-run ring buffer.
const SAFE_TOKEN_RE = /^[A-Za-z0-9_.:/-]{1,64}$/;

function safeToken(value: string | null | undefined): string | null {
   if (typeof value !== 'string' || !value) return null;
   return SAFE_TOKEN_RE.test(value) ? value : 'redacted';
}

function safeDuration(value: number | null | undefined): number | null {
   if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return null;
   return Math.round(value);
}

function safeInt(value: number | null | undefined): number | null {
   if (typeof value !== 'number' || !Number.isSafeInteger(value)) return null;
   return value;
}

export class TraceRingBuffer {
   private readonly buf: TraceEntry[] = [];
   private flushedIdx = 0;

   constructor(
      private readonly capacity = DEFAULT_TRACE_CAPACITY,
      private readonly monoNow: () => number = () =>
         typeof performance !== 'undefined' && typeof performance.now === 'function'
            ? performance.now()
            : Date.now(),
      readonly buildRev = BUILD_REV,
      readonly sdkVer = SDK_VER,
   ) {}

   record(input: TraceInput): TraceEntry {
      const entry: TraceEntry = {
         tsMonoMs: Math.max(0, Math.round(this.monoNow())),
         buildRev: this.buildRev,
         sdkVer: this.sdkVer,
         rawEnvelope: input.rawEnvelope,
         eventType: typeof input.eventType === 'number'
            ? input.eventType
            : safeToken(input.eventType),
         source: input.source ?? 'system',
         cid: safeInt(input.cid),
         stateFlags: {
            mounted: Boolean(input.stateFlags.mounted),
            overlay: Boolean(input.stateFlags.overlay),
            bg: Boolean(input.stateFlags.bg),
            worn: Boolean(input.stateFlags.worn),
            bridgeReady: Boolean(input.stateFlags.bridgeReady),
            writing: Boolean(input.stateFlags.writing),
            acting: Boolean(input.stateFlags.acting),
         },
         commandId: safeToken(input.commandId),
         screen: safeToken(input.screen),
         focusId: safeToken(input.focusId),
         rev: safeInt(input.rev),
         epoch: safeInt(input.epoch),
         dropReason: safeToken(input.dropReason),
         resultStatus: safeToken(input.resultStatus),
         ackMs: safeDuration(input.ackMs),
         lensMs: safeDuration(input.lensMs),
      };
      if (this.buf.length >= this.capacity) {
         this.buf.shift();
         if (this.flushedIdx > 0) this.flushedIdx--;
      }
      this.buf.push(entry);
      return entry;
   }

   snapshot(): TraceEntry[] {
      return this.buf.map(e => ({ ...e, stateFlags: { ...e.stateFlags } }));
   }

   pendingFlush(maxBatch = DEFAULT_TRACE_FLUSH_BATCH, maxBytes = DEFAULT_TRACE_FLUSH_MAX_BYTES): TraceEntry[] {
      if (this.flushedIdx >= this.buf.length || maxBatch <= 0) return [];
      const batch: TraceEntry[] = [];
      let estBytes = 16; // {"entries":[]}
      const limit = Math.min(this.buf.length, this.flushedIdx + maxBatch);
      for (let i = this.flushedIdx; i < limit; i++) {
         const entry = this.buf[i]!;
         const entryBytes = JSON.stringify(entry).length + 1;
         if (batch.length > 0 && estBytes + entryBytes > maxBytes) break;
         batch.push({ ...entry, stateFlags: { ...entry.stateFlags } });
         estBytes += entryBytes;
      }
      this.flushedIdx += batch.length;
      return batch;
   }

   clear(): void {
      this.buf.length = 0;
      this.flushedIdx = 0;
   }

   count(): number {
      return this.buf.length;
   }

   exportJson(): string {
      return JSON.stringify({
         buildRev: this.buildRev,
         sdkVer: this.sdkVer,
         count: this.buf.length,
         entries: this.buf,
      });
   }
}

export type WindowTraceHandle = {
   readonly buildRev: string;
   readonly sdkVer: string;
   count(): number;
   snapshot(): TraceEntry[];
   clear(): void;
   exportJson(): string;
};

export function exposeWindowTrace(trace: TraceRingBuffer, target: Record<string, unknown> = globalThis as Record<string, unknown>): WindowTraceHandle {
   const handle: WindowTraceHandle = {
      buildRev: trace.buildRev,
      sdkVer: trace.sdkVer,
      count: () => trace.count(),
      snapshot: () => trace.snapshot(),
      clear: () => trace.clear(),
      exportJson: () => trace.exportJson(),
   };
   target.__ternG2Trace = handle;
   return handle;
}
