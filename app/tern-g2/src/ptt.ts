import { AudioInputSource, type AudioEventPayload, type EvenAppBridge } from '@evenrealities/even_hub_sdk';
import type { AudioChunkPhase, AudioPolicy, Link } from './protocol';
import type { TraceRingBuffer, TraceStateFlags } from './trace';

export const PTT_SAMPLE_RATE = 16000;
export const PTT_MIN_DURATION_MS = 200;
export const PTT_MAX_DURATION_MS = 30_000;
export const PTT_SILENCE_TIMEOUT_MS = 8_000;
const PCM16_SPEECH_PEAK_THRESHOLD = 320;

export type PttTimers = {
   setTimeout(fn: () => void, ms: number): ReturnType<typeof setTimeout>;
   clearTimeout(id: ReturnType<typeof setTimeout>): void;
};

export type PttContext = {
   readonly worn: boolean;
   readonly osOverlayOpen: boolean;
   readonly appBackground: boolean;
   readonly carlyCallActive: boolean;
   readonly audioPolicy: AudioPolicy | undefined;
   readonly screen: string | null;
   readonly rev: number | null;
   readonly epoch: number | null;
   readonly stateFlags: TraceStateFlags;
   readonly link: Link | null;
};

export type PttBleGate = {
   waitForIdle(): Promise<void>;
   setAudioActive(active: boolean): void;
};

export function hasPcm16Speech(pcm: Uint8Array): boolean {
   const samples = Math.floor(pcm.byteLength / 2);
   if (samples === 0) return false;
   const view = new DataView(pcm.buffer, pcm.byteOffset, samples * 2);
   for (let i = 0; i < samples; i++) {
      const sample = Math.abs(view.getInt16(i * 2, true));
      if (sample >= PCM16_SPEECH_PEAK_THRESHOLD) return true;
   }
   return false;
}

export class G2PttController {
   private micOpen = false;
   private starting = false;
   private closing = false;
   private failed = false;
   private activeHoldId: string | null = null;
   private startedAt = 0;
   private lastSpeechAt = 0;
   private speechDetected = false;
   private totalBytes = 0;
   private sampleRate = PTT_SAMPLE_RATE;
   private activeLink: Link | null = null;
   private maxTimer: ReturnType<typeof setTimeout> | null = null;
   private silenceTimer: ReturnType<typeof setTimeout> | null = null;
   private silenceTimeoutMs = PTT_SILENCE_TIMEOUT_MS;
   private streamQueue: Promise<void> = Promise.resolve();
   private pendingCancelReason: string | null = null;
   private pendingFinish = false;

   constructor(
      private readonly bridge: Pick<EvenAppBridge, 'audioControl'>,
      private readonly bleGate: PttBleGate,
      private readonly trace?: TraceRingBuffer,
      private readonly now: () => number = Date.now,
      private readonly timers: PttTimers = {
         setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
         clearTimeout: id => globalThis.clearTimeout(id),
      },
   ) {}

   isActive(): boolean {
      return this.micOpen || this.starting || this.closing;
   }

   currentHoldId(): string | null {
      return this.activeHoldId;
   }

   private clearTimers() {
      if (this.maxTimer !== null) {
         this.timers.clearTimeout(this.maxTimer);
         this.maxTimer = null;
      }
      if (this.silenceTimer !== null) {
         this.timers.clearTimeout(this.silenceTimer);
         this.silenceTimer = null;
      }
   }

   private resetSilenceTimer(ctxSnapshot: () => PttContext) {
      if (this.silenceTimer !== null) {
         this.timers.clearTimeout(this.silenceTimer);
      }
      this.silenceTimer = this.timers.setTimeout(() => {
         this.silenceTimer = null;
         if (!this.micOpen) return;
         const ctx = ctxSnapshot();
         if (this.speechDetected) {
            void this.stop(ctx, 'silence_end');
         } else {
            void this.cancel(ctx, 'silence_timeout');
         }
      }, this.silenceTimeoutMs);
   }

   private recordTrace(
      ctx: PttContext,
      eventType: string,
      dropReason: string | null,
      resultStatus: string | null,
   ) {
      this.trace?.record({
         rawEnvelope: 'ptt',
         eventType,
         source: 'glasses_r',
         stateFlags: ctx.stateFlags,
         commandId: this.activeHoldId,
         screen: ctx.screen,
         rev: ctx.rev,
         epoch: ctx.epoch,
         dropReason,
         resultStatus,
      });
   }

   canStart(ctx: PttContext): { ok: true } | { ok: false; reason: string } {
      if (this.closing) return { ok: false, reason: 'ptt_closing' };
      if (!ctx.audioPolicy?.pttAllowed) return { ok: false, reason: 'ptt_disallowed' };
      if (!ctx.worn) return { ok: false, reason: 'ptt_not_worn' };
      if (ctx.osOverlayOpen) return { ok: false, reason: 'ptt_blocked_overlay' };
      if (ctx.appBackground) return { ok: false, reason: 'ptt_blocked_background' };
      if (ctx.carlyCallActive || ctx.audioPolicy.carlyCallActive) {
         return { ok: false, reason: 'ptt_blocked_carly_call' };
      }
      if (!ctx.link || typeof ctx.link.audio !== 'function') {
         return { ok: false, reason: 'ptt_no_audio_link' };
      }
      return { ok: true };
   }

   async start(holdId: string, getCtx: () => PttContext): Promise<boolean> {
      const ctx = getCtx();
      if (this.micOpen || this.starting) {
         this.recordTrace(ctx, 'start', 'ptt_already_active', null);
         return false;
      }
      const gate = this.canStart(ctx);
      if (!gate.ok) {
         this.recordTrace(ctx, 'start', gate.reason, null);
         return false;
      }

      this.starting = true;
      this.failed = false;
      this.activeHoldId = holdId;
      this.activeLink = ctx.link;
      this.pendingCancelReason = null;
      this.pendingFinish = false;
      this.sampleRate = ctx.audioPolicy?.sampleRate ?? PTT_SAMPLE_RATE;
      const maxDurationMs = Math.min(PTT_MAX_DURATION_MS, Math.max(PTT_MIN_DURATION_MS, ctx.audioPolicy?.maxDurationMs ?? PTT_MAX_DURATION_MS));
      this.silenceTimeoutMs = Math.max(1000, ctx.audioPolicy?.silenceTimeoutMs ?? PTT_SILENCE_TIMEOUT_MS);

      this.bleGate.setAudioActive(true);
      try {
         await this.bleGate.waitForIdle();
      } catch {
         this.starting = false;
         this.activeHoldId = null;
         this.activeLink = null;
         this.bleGate.setAudioActive(false);
         this.recordTrace(getCtx(), 'start', 'ble_idle_failed', null);
         return false;
      }

      // Re-check preconditions & cancel/release that arrived while waiting for BLE idle.
      const afterWait = getCtx();
      const postGate = this.canStart(afterWait);
      if (this.pendingCancelReason !== null || this.pendingFinish || !postGate.ok) {
         const reason = this.pendingCancelReason ?? (this.pendingFinish ? 'released_before_open' : postGate.ok ? 'cancelled' : postGate.reason);
         this.starting = false;
         this.activeHoldId = null;
         this.activeLink = null;
         this.pendingCancelReason = null;
         this.pendingFinish = false;
         this.bleGate.setAudioActive(false);
         this.recordTrace(afterWait, 'start', reason, 'cancelled');
         return false;
      }

      let opened = false;
      try {
         opened = await this.bridge.audioControl(true, AudioInputSource.Glasses);
      } catch {
         opened = false;
      }

      this.starting = false;
      if (!opened) {
         this.activeHoldId = null;
         this.activeLink = null;
         this.bleGate.setAudioActive(false);
         this.recordTrace(getCtx(), 'start', 'audio_control_open_failed', 'rejected');
         return false;
      }

      this.micOpen = true;
      this.startedAt = this.now();
      this.lastSpeechAt = this.startedAt;
      this.speechDetected = false;
      this.totalBytes = 0;

      // If cancel or release raced while audioControl(true) was awaiting, immediately close cleanly.
      if (this.pendingCancelReason !== null) {
         const reason = this.pendingCancelReason;
         this.pendingCancelReason = null;
         await this.closeSession(getCtx(), 'cancel', reason);
         return false;
      }
      if (this.pendingFinish) {
         this.pendingFinish = false;
         await this.closeSession(getCtx(), 'cancel', 'too_short');
         return false;
      }

      this.maxTimer = this.timers.setTimeout(() => {
         this.maxTimer = null;
         if (this.micOpen) void this.stop(getCtx(), 'max_duration');
      }, maxDurationMs);
      this.resetSilenceTimer(getCtx);
      this.recordTrace(afterWait, 'start', null, 'open');
      return true;
   }

   handleAudioEvent(audio: AudioEventPayload, getCtx: () => PttContext): void {
      const pcm = audio.audioPcm;
      if (!this.micOpen || !this.activeHoldId || !this.activeLink?.audio) {
         // Always zero incoming audio buffers even when dropped.
         pcm.fill(0);
         return;
      }
      if (pcm.byteLength === 0) return;

      const holdId = this.activeHoldId;
      const link = this.activeLink;
      const sampleRate = this.sampleRate;
      const chunk = new Uint8Array(pcm.byteLength);
      chunk.set(pcm);
      // Zero SDK-owned payload immediately after staging our send buffer.
      pcm.fill(0);

      this.totalBytes += chunk.byteLength;
      if (hasPcm16Speech(chunk)) {
         this.speechDetected = true;
         this.lastSpeechAt = this.now();
         this.resetSilenceTimer(getCtx);
      } else if (this.now() - this.lastSpeechAt >= this.silenceTimeoutMs) {
         chunk.fill(0);
         if (this.speechDetected) void this.stop(getCtx(), 'silence_end');
         else void this.cancel(getCtx(), 'silence_timeout');
         return;
      }

      this.streamQueue = this.streamQueue
         .then(async () => {
            try {
               if (!this.failed && !await link.audio?.(holdId, 'chunk', chunk, sampleRate)) this.failed = true;
            } catch {
               this.failed = true;
            } finally {
               chunk.fill(0);
            }
         });
   }

   async stop(ctx: PttContext, reason = 'release'): Promise<void> {
      if (this.starting) {
         this.pendingFinish = true;
         return;
      }
      if (!this.micOpen) return;
      const elapsed = this.now() - this.startedAt;
      const phase: AudioChunkPhase = elapsed < PTT_MIN_DURATION_MS || this.totalBytes === 0 ? 'cancel' : 'end';
      const dropReason = phase === 'cancel' ? (elapsed < PTT_MIN_DURATION_MS ? 'too_short' : 'empty_audio') : null;
      await this.closeSession(ctx, phase, dropReason ?? reason);
   }

   async cancel(ctx: PttContext, reason: string): Promise<void> {
      if (this.starting) {
         this.pendingCancelReason = reason;
         return;
      }
      if (!this.micOpen) return;
      await this.closeSession(ctx, 'cancel', reason);
   }

   private async closeSession(ctx: PttContext, phase: AudioChunkPhase, reason: string): Promise<void> {
      const holdId = this.activeHoldId;
      const link = this.activeLink;
      const sampleRate = this.sampleRate;
      const wasMicOpen = this.micOpen;

      this.micOpen = false;
      this.clearTimers();
      this.activeHoldId = null;
      this.activeLink = null;
      this.totalBytes = 0;
      this.speechDetected = false;

      // Close the physical microphone immediately, not after queued network I/O.
      this.closing = true;
      if (wasMicOpen) {
         await this.bridge.audioControl(false).catch(() => false);
      }
      this.bleGate.setAudioActive(false);

      await this.streamQueue;
      if (this.failed) phase = 'cancel';
      if (holdId && link?.audio) {
         const ok = await link.audio(holdId, phase, new Uint8Array(0), sampleRate).catch(() => false);
         if (!ok) this.failed = true;
      }
      this.closing = false;

      this.trace?.record({
         rawEnvelope: 'ptt',
         eventType: phase,
         source: 'glasses_r',
         stateFlags: ctx.stateFlags,
         commandId: holdId,
         screen: ctx.screen,
         rev: ctx.rev,
         epoch: ctx.epoch,
         dropReason: this.failed ? 'upload_failed' : phase === 'cancel' ? reason : null,
         resultStatus: this.failed ? 'unknown' : phase,
      });
   }
}
