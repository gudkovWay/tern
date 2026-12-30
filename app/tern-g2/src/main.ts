import { waitForEvenAppBridge } from '@evenrealities/even_hub_sdk';
import { display, observe } from './even';
import { Lens } from './lens';
import { companion, HttpError, pair, TOKEN, WIDGET, type Wear } from './protocol';

const form = document.querySelector('form')!;
const code = document.querySelector<HTMLInputElement>('#code')!;
const submit = form.querySelector('button')!;
const status = document.querySelector<HTMLElement>('#status')!;
const language = document.querySelector<HTMLButtonElement>('#language')!;
const labels = document.querySelectorAll<HTMLElement>('[data-en]');
const messages = {
   waiting: ['Ожидание Even Hub…', 'Waiting for Even Hub…'],
   failed: ['Откройте плагин заново в Even Hub.', 'Reopen the plugin in Even Hub.'],
   pair: ['Нужно подключить Tern.', 'Pair with Tern to continue.'],
   pairing: ['Подключение…', 'Pairing…'],
   denied: ['Код не принят. Получите новый код в Tern.', 'Code rejected. Get a new code in Tern.'],
   expired: ['Связь с Tern отозвана. Введите новый код.', 'Pairing expired. Enter a new code.'],
   unavailable: ['Не удалось подключиться. Проверьте Tern и разрешение на локальную сеть.', 'Could not pair. Check Tern and local network access.'],
   worn: ['Очки надеты · линза не готова', 'Worn · display not ready'],
   off: ['Очки сняты', 'Not worn'],
   case: ['Очки в футляре', 'In case'],
   charging: ['Очки заряжаются', 'Charging'],
   unknown: ['Нет данных о положении очков', 'Wear status unknown'],
   disconnected: ['Очки отключены', 'Disconnected'],
   background: ['Проекция на паузе', 'Display paused'],
   stale: ['Очки надеты · нет свежих данных Tern', 'Worn · no recent Tern data'],
   live: ['Очки надеты · данные Tern актуальны', 'Worn · Tern data up to date'],
} as const;
let current: keyof typeof messages = 'waiting';
let english = false;
function show(key: keyof typeof messages, kind = '') {
   current = key;
   const text = messages[key][english ? 1 : 0];
   if (status.textContent !== text) status.textContent = text;
   status.dataset.kind = kind;
}

language.onclick = () => {
   english = !english;
   document.documentElement.lang = english ? 'en' : 'ru';
   language.lang = english ? 'ru' : 'en';
   language.textContent = english ? 'Русский' : 'English';
   labels.forEach(label => {
      label.dataset.ru ??= label.textContent ?? '';
      label.textContent = english ? label.dataset.en! : label.dataset.ru;
   });
   show(current, status.dataset.kind);
};

async function start() {
   const bridge = await waitForEvenAppBridge();
   let paired = false;
   function report({ ready, wear }: { ready: boolean; wear: Wear }, fresh: boolean) {
      if (!paired) return;
      if (ready && fresh) show('live', 'live');
      else show(ready ? 'stale' : wear);
   }
   const lens = new Lens(display(bridge), () => {
      paired = false;
      show('expired', 'error');
      form.hidden = false;
      submit.disabled = true;
      void Promise.allSettled([bridge.setLocalStorage(TOKEN, ''), bridge.setLocalStorage(WIDGET, '')])
         .then(results => {
            if (!results.every(result => result.status === 'fulfilled' && result.value)) show('failed', 'error');
         })
         .finally(() => { submit.disabled = false; });
   }, report);
   observe(bridge, lens);
   function connect(token: string) {
      paired = true;
      form.hidden = true;
      show('unknown');
      lens.connect(companion(token));
   }
   form.onsubmit = async event => {
      event.preventDefault();
      if (submit.disabled || form.hidden || !form.reportValidity()) return;
      submit.disabled = true;
      code.disabled = true;
      show('pairing');
      try {
         connect(await pair(bridge, code.value));
      } catch (error) {
         show(error instanceof HttpError && error.status === 401 ? 'denied' : 'unavailable', 'error');
      } finally {
         code.value = '';
         code.disabled = false;
         submit.disabled = false;
      }
   };
   const [token, widget] = await Promise.all([bridge.getLocalStorage(TOKEN), bridge.getLocalStorage(WIDGET)]);
   if (token && widget && token !== widget) connect(token);
   else {
      form.hidden = false;
      show('pair');
   }
}

void start().catch(() => show('failed', 'error'));
