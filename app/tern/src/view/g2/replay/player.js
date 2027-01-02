(() => {
    'use strict';
    const $ = id => document.getElementById(id);
    const clips = JSON.parse($('clips').textContent);
    const phone = window.TernReplay;
    const screens = new Map(Object.entries({home:'Входящие', sessions:'Сессии', queue:'Запросы Tern', question:'Вопрос', call:'Carly', ayugram:'AyuGram', thread:'Переписка', delivery:'Доставка', dictation:'Диктовка', review:'Проверка', notices:'Уведомления', learn:'Учёба'}));
    const actions = new Map(Object.entries({up:'Свайп вверх', down:'Свайп вниз', select:'Тап', back:'Назад', double:'Двойной тап', hold_start:'Удержание', hold_end:'Отпускание', menu:'Меню', voice:'Голосовая команда', save:'Сохранить повтор'}));
    const seconds = ms => (ms / 1000).toFixed(1) + ' с';
    const stamp = c => new Date(c.saved).toLocaleString('ru', {day:'numeric', month:'short', hour:'2-digit', minute:'2-digit', second:'2-digit'}) + ' · ' + seconds(c.duration);
    const status = message => { $('status').textContent = message; };
    window.replayStatus = status;
    let clip, compare, ms = 0, playing = false, start = 0, raf, sharing = false;
    let background, exporting = false, cancelled = false;
    const frame = (c, t) => c.frames.findLast(f => f.ms <= t) || c.frames[0];
    const gesture = (c, t) => c.events.findLast(e => e.ms <= t && t-e.ms < 1300 && actions.has(e.kind) && (e.status === 'received' || e.kind === 'voice' || e.kind === 'save'));

    // A new display list from allowlisted literals, not a blur or a text filter.
    // Neither notes nor screenshots nor arbitrary labels enter the public canvas.
    function display(f, safe) {
        if (!safe && !f.masked) return f;
        const title = screens.get(f.screen) || 'Tern';
        const home = f.screen === 'home';
        const learn = f.screen === 'learn';
        const labels = ['Уведомления','Запросы','Сессии','Carly','Учёба'];
        const gradeLabels = ['Помню','Трудно','Снова','Неясно'];
        if (learn) {
            return {
                title: 'Учёба',
                lines: f.items.length
                    ? ['Оцените ответ']
                    : f.review
                        ? ['Ответ на карточку', '────────────']
                        : ['Вопрос карточки', '────────────'],
                items: f.items.map((_, i) => gradeLabels[i] || `Оценка ${i+1}`),
                footer: f.items.length
                    ? '1×: Оценить · 2×: Назад'
                    : f.review
                        ? '1×: Оценить · 2×: Назад'
                        : '1×: Ответ · 2×: Назад',
                selected: f.selected,
            };
        }
        return {
            title: home ? 'Tern' : title,
            lines: home ? ['Активная сессия', 'В работе'] : f.lines.map((_, i) => i ? '────────────' : f.screen === 'question' ? 'Вопрос агента' : 'Содержимое скрыто'),
            items: f.items.map((_, i) => home ? labels[i] || 'Раздел' : `${f.screen === 'sessions' ? 'Сессия' : f.screen === 'question' ? 'Вариант' : 'Элемент'} ${i+1}`),
            footer: f.review ? 'Подтверждение' : 'Свайп: выбор    2×: Назад', selected: f.selected,
        };
    }

    function paint(canvas, c, t, style, bg) {
        const f = frame(c,t), d = display(f, style !== 'private');
        const ctx = canvas.getContext('2d', {alpha:false});
        ctx.fillStyle = '#020603'; ctx.fillRect(0,0,576,288);
        ctx.save();
        if (style === 'pov' && bg) {
            const w = bg.videoWidth || bg.naturalWidth, h = bg.videoHeight || bg.naturalHeight;
            const k = Math.max(576/w,288/h);
            ctx.drawImage(bg,(576-w*k)/2,(288-h*k)/2,w*k,h*k);
            ctx.fillStyle = 'rgba(0,8,0,.46)'; ctx.fillRect(0,0,576,288);
            ctx.translate(58,29); ctx.scale(.8,.8); ctx.shadowColor = '#2cff53'; ctx.shadowBlur = 5;
        }
        const green = '#80ff91', dim = '#62cc79';
        function text(value, x, y, width, size = 21, ink = green) {
            ctx.font = `500 ${size}px system-ui,sans-serif`; ctx.fillStyle = ink;
            let line = value;
            if (ctx.measureText(line).width > width) {
                while (line && ctx.measureText(line+'…').width > width) line = line.slice(0,-1);
                line += '…';
            }
            ctx.fillText(line,x,y);
        }
        const home = f.screen === 'home' || f.screen === 'ayugram';
        const learn = f.screen === 'learn';
        const learnGrade = learn && d.items.length > 0;
        const question = f.screen === 'question';
        const title = d.title || screens.get(f.screen) || 'Tern';
        if (home) {
            text('>_',16,46,34); text(title,52,46,180);
            ctx.strokeStyle = dim; ctx.beginPath(); ctx.roundRect(16,76,224,72,7); ctx.stroke();
            d.lines.slice(0,2).forEach((v,i)=>text(v,24,104+i*30,208,18));
            text(screens.get(f.screen),264,46,296,20,dim);
        } else if (learn) {
            text(title,16,45,476,21,dim);
            if (f.pages>1) text(`${f.page}/${f.pages}`,502,45,58,15,dim);
            if (learnGrade) {
                d.lines.slice(0,2).forEach((v,i)=>text(v,16,74+i*24,544,18));
            } else if (f.review) {
                ctx.fillStyle = '#06150C'; ctx.fillRect(16,58,544,168);
                ctx.strokeStyle = '#6BFF9E'; ctx.lineWidth = 2;
                ctx.beginPath(); ctx.roundRect(16,58,544,168,8); ctx.stroke();
                ctx.lineWidth = 1;
                d.lines.slice(0,4).forEach((v,i)=>text(v,30,90+i*34,516,19));
            } else {
                d.lines.slice(0,4).forEach((v,i)=>text(v,16,84+i*34,544,20));
            }
        } else {
            text(title,16,45,476,21,dim);
            if (f.pages>1) text(`${f.page}/${f.pages}`,502,45,58,15,dim);
            if (!d.items.length || question) d.lines.slice(0,question?2:5).forEach((v,i)=>text(v,16,82+i*32,544));
        }
        const x = home ? 264 : 16, w = home ? 296 : 544;
        if (learnGrade) {
            const y = 122, step = 28, rowH = 26, visible = 4;
            const first = Math.max(0,(d.selected ?? 0)-visible+1);
            d.items.slice(first,first+visible).forEach((v,i)=>{
                if (i+first === d.selected) {
                    ctx.strokeStyle = green; ctx.beginPath(); ctx.roundRect(x,y+step*i,w,rowH,5); ctx.stroke();
                }
                text(v,x+9,y+18+step*i,w-18,16);
            });
        } else {
            const y = question ? 128 : 76, visible = question ? 2 : 4;
            const first = Math.max(0,(d.selected ?? 0)-visible+1);
            d.items.slice(first,first+visible).forEach((v,i)=>{
                if (i+first === d.selected) {
                    ctx.strokeStyle = green; ctx.beginPath(); ctx.roundRect(x,y+39*i,w,35,6); ctx.stroke();
                }
                text(v,x+9,y+25+39*i,w-18,20);
            });
        }
        text(d.footer,16,home?232:257,home?224:544,16,dim);
        if (style === 'demo') {
            const event = gesture(c,t);
            if (event) {
                ctx.fillStyle = green; ctx.fillRect(0,244,576,44);
                text(actions.get(event.kind),18,273,412,21,'#020603');
                text(seconds(event.ms),476,273,90,18,'#020603');
            }
        }
        ctx.restore();
    }

    function seek(t) {
        ms = Math.round(Math.max(0,Math.min(t,clip.duration)));
        $('time').value = ms;
        $('clock').textContent = `${seconds(ms)} / ${seconds(clip.duration)}`;
        const f = frame(clip,ms), event = gesture(clip,ms);
        $('current').textContent = [screens.get(f.screen)||'Tern', event && actions.get(event.kind), !sharing && `#${f.rev}`].filter(Boolean).join(' · ');
        if (background instanceof HTMLVideoElement && !playing && !exporting) background.currentTime = ms/1000 % background.duration;
        paint($('hud'),clip,ms,sharing ? $('style').value : 'private',background);
        const dual = !sharing && !!compare;
        $('screens').classList.toggle('compare',dual);
        $('other').hidden = $('before').hidden = !dual;
        if (dual) paint($('after'),compare,ms + (compare.mark ?? 0) - (clip.mark ?? 0),'private');
    }
    function pause() {
        playing = false; cancelAnimationFrame(raf); background?.pause?.();
        $('play').textContent = '▶'; $('play').setAttribute('aria-label','Воспроизвести');
    }
    function tick() {
        seek(performance.now()-start);
        if (ms >= clip.duration) pause(); else raf = requestAnimationFrame(tick);
    }
    $('play').onclick = () => {
        if (playing) return pause();
        if (ms >= clip.duration) seek(0);
        playing = true; start = performance.now()-ms;
        if (sharing && $('style').value === 'pov') background?.play?.().catch(()=>pause());
        $('play').textContent = 'Ⅱ'; $('play').setAttribute('aria-label','Пауза'); tick();
    };
    $('time').oninput = () => { pause(); seek(+$('time').value); };
    $('compare').onchange = () => { compare = clips[$('compare').value]; seek(ms); };
    $('mark').onclick = () => { clip.mark = ms; $('mark').textContent = 'Метка · '+seconds(ms); seek(ms); };
    $('note').oninput = () => { clip.note = $('note').value; };
    function mode(isPublic) {
        pause(); sharing = isPublic;
        $('private').setAttribute('aria-pressed',!sharing); $('public').setAttribute('aria-pressed',sharing);
        $('feedback').hidden = $('versions').hidden = sharing; $('share').hidden = !sharing;
        status(''); seek(ms);
    }
    $('private').onclick = () => mode(false);
    $('public').onclick = () => mode(true);
    function showPhoto() {
        $('remove').hidden = $('photo').hidden = !clip.photo;
        if (clip.photo) $('photo').src = clip.photo; else $('photo').removeAttribute('src');
    }
    function select() {
        clip = clips[+$('history').value]; compare = null;
        $('time').max = clip.duration; $('note').value = clip.note;
        $('mark').textContent = clip.mark == null ? 'Отметить момент' : 'Метка · '+seconds(clip.mark);
        $('target').value = clip.target === 'Phone' ? 'Desktop' : clip.target;
        $('target').onchange(); showPhoto();
        $('versions').textContent = `Tern ${clip.tern} · G2 ${clip.plugin}`;
        $('compare').replaceChildren(new Option('Сравнить с…',''));
        clips.forEach((c,i)=>{if (c!==clip) $('compare').add(new Option(stamp(c),i));});
        $('compare').disabled = clips.length < 2;
        $('events').replaceChildren();
        $('count').textContent = `${clip.frames.length} кадров · ${clip.events.length} событий`;
        for (const e of clip.events) {
            const btn = document.createElement('button');
            btn.textContent = [seconds(e.ms), actions.get(e.kind)||e.kind, e.source, e.status, e.reason, e.ack!=null && `ACK ${e.ack} мс`, e.lens!=null && `HUD ${e.lens} мс`].filter(Boolean).join(' · ');
            btn.onclick = () => {pause();seek(e.ms);}; $('events').append(btn);
        }
        mode(clip.demo); seek(clip.mark ?? 0);
    }
    $('target').onchange = () => { $('send').textContent = $('target').value === 'Phone' ? 'Сохранить' : 'Передать на ПК'; };
    $('send').onclick = () => {
        const {saved,note,mark,photo} = clip;
        const ok = phone.submit(JSON.stringify({saved,note,mark:mark??ms,photo,target:$('target').value}));
        status(ok ? 'Сохраняю…' : 'Не удалось передать эпизод');
    };
    $('json').onclick = () => download(new Blob([JSON.stringify(clip)],{type:'application/json'}),'private.json');
    $('exit').onclick = () => phone.close();
    $('phone').hidden = $('exit').hidden = !phone; $('desktop').hidden = !!phone;
    $('remove').onclick = () => {clip.photo=null;showPhoto();};
    $('lens').onchange = async () => {
        const file = $('lens').files[0], selected = clip;
        if (!file) return;
        try {
            const img = await createImageBitmap(file);
            const ratio = Math.min(1, 900/Math.max(img.width,img.height));
            const canvas = document.createElement('canvas');
            canvas.width = Math.max(1, Math.round(img.width*ratio)); canvas.height = Math.max(1, Math.round(img.height*ratio));
            canvas.getContext('2d').drawImage(img,0,0,canvas.width,canvas.height); img.close();
            const photo = canvas.toDataURL('image/jpeg',.7);
            if (photo.length > 192000) throw Error('Выбери фото меньшего размера');
            selected.photo = photo; showPhoto(); status('Фото только для разбора');
        } catch(e) {status(e.message);} finally { $('lens').value=''; }
    };
    $('style').onchange = () => {
        const pov = $('style').value === 'pov';
        $('pick').hidden = !pov;
        $('export').disabled = pov && !background;
        $('privacy').textContent = pov ? 'Фон будет виден целиком в пределах кадра. Проверь его перед отправкой. Звук не записывается.' : 'Без личного текста, фото линзы и звука. PNG — выбранный кадр, MP4 и GIF — весь эпизод.';
        pause(); seek(ms);
    };
    $('bg').onchange = async () => {
        const file = $('bg').files[0]; if (!file) return;
        pause(); const url = URL.createObjectURL(file);
        const media = document.createElement(file.type.startsWith('video/')?'video':'img');
        try {
            await new Promise((resolve,reject)=>{
                media.onerror = ()=>reject(Error('Не удалось прочитать фон'));
                media.onload = media.onloadeddata = resolve;
                media.muted = media.loop = media.playsInline = true; media.src=url;
            });
            if (background) URL.revokeObjectURL(background.src);
            background = media; media.onseeked = ()=>{ if (!playing && !exporting && sharing && $('style').value==='pov') paint($('hud'),clip,ms,'pov',media); };
            $('style').onchange(); status('');
        } catch(e) { URL.revokeObjectURL(url); status(e.message); } finally { $('bg').value=''; }
    };
    function download(blob,ext) {
        const a = document.createElement('a'); a.href=URL.createObjectURL(blob);
        a.download=`G2-Replay.${ext}`; a.click(); setTimeout(()=>URL.revokeObjectURL(a.href),30000);
    }
    $('cancel').onclick = ()=>{cancelled=true;};
    $('export').textContent = phone ? 'Поделиться' : 'Скачать';
    $('export').onclick = async () => {
        if (!sharing || exporting) return;
        pause(); exporting=true; cancelled=false; $('editor').inert=true; $('history').disabled=true; $('cancel').hidden=false;
        const ext = $('format').value.toLowerCase(), style = $('style').value;
        const bg = style==='pov' ? background : null;
        const canvas=document.createElement('canvas'); canvas.width=576; canvas.height=288;
        try {
            const blob=await ReplayMedia.encode(canvas,ext,clip.duration,ms,bg,t=>{
                if (cancelled) throw Error('Экспорт отменён');
                paint(canvas,clip,t,style,bg);
                status(`Экспорт · ${Math.round(100*t/Math.max(1,clip.duration))}%`);
            });
            if (cancelled) throw Error('Экспорт отменён');
            if (phone) await ReplayMedia.share(phone,blob,ext,()=>cancelled); else download(blob,ext);
            status(phone ? 'Выбери приложение для отправки' : 'Файл подготовлен');
        } catch(e) { status(e.message); }
        finally { exporting=false; $('editor').inert=false; $('history').disabled=false; $('cancel').hidden=true; seek(ms); }
    };
    document.addEventListener('visibilitychange',()=>{if(document.hidden){ pause(); cancelled=true; }});
    clips.forEach((c,i)=>$('history').add(new Option(stamp(c),i)));
    $('history').onchange=select; select();
})();