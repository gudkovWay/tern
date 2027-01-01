// Offline encoders. Inputs are freshly drawn public pixels, never the editor
// canvas, source audio, private clip JSON or camera metadata.
const ReplayMedia = (() => {
    'use strict';
    const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
    const le16 = n => [n & 255, (n >> 8) & 255];

    // GIF89a: one global 3:3:2 palette, a fresh LZW dictionary per frame.
    function gifFrame(pixels, delayCs) {
        const bytes = [33,249,4,4,...le16(delayCs),0,0,44,0,0,0,0,...le16(pixels.width),...le16(pixels.height),0,8];
        const dict = new Map();
        let next = 258, size = 9, bits = 0, count = 0, block = 0;
        function byte(value) {
            if (!block || bytes[block] === 255) { block=bytes.length; bytes.push(0); }
            bytes[block]++; bytes.push(value & 255);
        }
        function emit(code) {
            bits |= code << count; count += size;
            while (count >= 8) { byte(bits); bits >>>= 8; count -= 8; }
            // The decoder adds the previous phrase after reading this code.
            if (next === (1 << size) && size < 12) size++;
        }
        emit(256);
        let prefix = -1;
        const p = pixels.data;
        for (let i=0; i<p.length; i+=4) {
            const color = (p[i]&224) | ((p[i+1]>>3)&28) | (p[i+2]>>6);
            if (prefix < 0) { prefix = color; continue; }
            const key = (prefix << 8) | color, code = dict.get(key);
            if (code != null) { prefix = code; continue; }
            emit(prefix);
            if (next < 4096) dict.set(key,next++);
            else { emit(256); dict.clear(); next=258; size=9; }
            prefix=color;
        }
        emit(prefix); emit(257); if (count) byte(bits);
        bytes.push(0);
        return new Uint8Array(bytes);
    }
    async function position(bg,t) {
        if (!(bg instanceof HTMLVideoElement)) return;
        const target = (t/1000) % bg.duration;
        if (!bg.seeking && Math.abs(target-bg.currentTime)<.001) return;
        await new Promise((resolve,reject)=>{
            const timer=setTimeout(()=>finish(false),4000);
            function finish(ok) {
                clearTimeout(timer); bg.removeEventListener('seeked',done);
                if (ok) resolve(); else reject(Error('Не удалось прочитать кадр видео'));
            }
            function done() { finish(true); }
            bg.addEventListener('seeked',done); bg.currentTime=target;
        });
    }
    async function gif(canvas,duration,bg,draw) {
        const ctx=canvas.getContext('2d',{alpha:false,willReadFrequently:true});
        const header=[...le16(canvas.width),...le16(canvas.height),247,0,0];
        for (let n=0;n<256;n++) header.push(Math.round((n>>5)*255/7),Math.round(((n>>2)&7)*255/7),(n&3)*85);
        const parts=['GIF89a',new Uint8Array(header),new Uint8Array([33,255,11]),'NETSCAPE2.0',new Uint8Array([3,1,0,0,0])];
        let bytes=0;
        for (let t=0;t<duration;t+=100) {
            await position(bg,t); draw(t);
            const frame=gifFrame(ctx.getImageData(0,0,canvas.width,canvas.height),Math.max(2,Math.min(10,Math.round((duration-t)/10))));
            bytes+=frame.length;
            if (bytes>48*1024*1024) throw Error('GIF больше 48 МБ. Выбери MP4 или более короткий эпизод');
            parts.push(frame); await delay(0);
        }
        parts.push(new Uint8Array([59]));
        return new Blob(parts,{type:'image/gif'});
    }
    async function movie(canvas,duration,bg,draw) {
        const mimeType=['video/mp4;codecs=avc1.42E01E','video/mp4','video/mp4;codecs=vp9'].find(type=>window.MediaRecorder?.isTypeSupported(type));
        if (!mimeType || !canvas.captureStream) throw Error('Запись MP4 недоступна в этом браузере. Открой эпизод на ПК или выбери GIF');
        await position(bg,0); draw(0);
        const stream=canvas.captureStream(20), parts=[];
        let recorder, failure;
        try {
            recorder=new MediaRecorder(stream,{mimeType,videoBitsPerSecond:1800000});
            recorder.ondataavailable=e=>{if(e.data.size) parts.push(e.data);};
            recorder.onerror=e=>{failure=e.error || Error('Сбой записи MP4');};
            const stopped=new Promise(resolve=>{recorder.onstop=resolve;});
            if (bg instanceof HTMLVideoElement) await bg.play();
            recorder.start();
            const start=performance.now();
            for (;;) {
                if (failure) throw failure;
                const t=Math.min(duration,performance.now()-start); draw(t);
                if (t>=duration) break;
                await delay(40);
            }
            recorder.stop(); await stopped;
            if (failure || !parts.length) throw failure || Error('Пустая запись MP4');
            return new Blob(parts,{type:'video/mp4'});
        } finally {
            if (recorder?.state==='recording') recorder.stop();
            stream.getTracks().forEach(t=>t.stop()); bg?.pause?.();
        }
    }
    async function encode(canvas,format,duration,ms,bg,draw) {
        if (format==='png') {
            await position(bg,ms); draw(ms);
            return new Promise((resolve,reject)=>canvas.toBlob(b=>b?resolve(b):reject(Error('Не удалось записать PNG')),'image/png'));
        }
        if (format==='gif') return gif(canvas,Math.max(100,duration),bg,draw);
        return movie(canvas,Math.max(250,duration),bg,draw);
    }
    async function share(phone,blob,ext,cancelled) {
        if (!phone.begin(ext,blob.size)) throw Error('Не удалось создать файл');
        try {
            for (let i=0;i<blob.size;i+=49152) {
                const bytes=new Uint8Array(await blob.slice(i,i+49152).arrayBuffer());
                if (cancelled()) throw Error('Экспорт отменён');
                if (!phone.append(btoa(String.fromCharCode(...bytes)))) throw Error('Не удалось записать файл');
            }
            if (!phone.finish()) throw Error('Файл не готов');
        } catch (error) {
            phone.abort();
            throw error;
        }
    }
    return {encode,share};
})();