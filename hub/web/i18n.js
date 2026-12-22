/* Офлайн-слой перевода интерфейса RU/EN/UK. Не меняет промпты, сообщения, команды и значения полей.
   Словари: i18n-en.js (BlackFoxEnglish), i18n-uk.js (BlackFoxUkrainian). Сетевых запросов нет. */
(() => {
  'use strict';
  const VARS = {en: 'BlackFoxEnglish', uk: 'BlackFoxUkrainian'};
  const DICTS = {en: globalThis.BlackFoxEnglish || null, uk: globalThis.BlackFoxUkrainian || null};
  // Словарь грузится только для выбранного языка (файлы по 1,5–2 МБ; русскому интерфейсу не нужны)
  function loadDict(lang, done){
    if(!VARS[lang]||DICTS[lang]){done();return;}
    const s=document.createElement('script');s.src='/i18n-'+lang+'.js?v=20261207';s.async=true;
    s.onload=()=>{DICTS[lang]=globalThis[VARS[lang]]||{};done();};s.onerror=()=>{DICTS[lang]={};done();};
    document.head.appendChild(s);
  }
  const LANGS = ['ru','en','uk'];
  let dictionary = {};
  const normalize = s => String(s).replace(/\s+/g, ' ').trim();
  let folded = new Map();
  const useDict = lang => { dictionary = DICTS[lang] || {}; folded = new Map(Object.entries(dictionary).map(([k,v])=>[k.toLocaleLowerCase('ru'),v])); };
  const missing = new Set();
  const lookup = s => dictionary[s] || folded.get(s.toLocaleLowerCase('ru'));
  const key = 'bf.language';
  const textState = new WeakMap(), attrState = new WeakMap();
  const excluded = 'script,style,pre,code,textarea,[contenteditable],.md,.thread-title,.tool-cmd,[data-no-translate],[translate="no"]';
  let language;
  try { language = localStorage.getItem(key); } catch (_) {}
  const query = new URLSearchParams(location.search).get('lang');
  const nav = navigator.language.toLowerCase();
  language = LANGS.includes(query) ? query : LANGS.includes(language) ? language : nav.startsWith('uk') ? 'uk' : nav.startsWith('ru') ? 'ru' : 'en';
  useDict(language);
  const cache = new Map();
  function translate(value) {
    if (typeof value !== 'string' || language === 'ru' || !/[А-Яа-яЁё]/.test(value)) return value;
    if (cache.has(value)) return cache.get(value);
    const n = normalize(value);
    let translated = lookup(n);
    if(!translated){
      const core=n.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu,'');
      const match=lookup(core);if(match)translated=n.replace(core,match);
    }
    if (!translated) translated = value.replace(/[А-Яа-яЁё][А-Яа-яЁё\s,;:!?…—–«»()\-]*/g, part => {
      const found = lookup(normalize(part));
      return found ? part.replace(part.trim(), found) : part;
    });
    else translated = value.replace(value.trim(), translated);
    if (cache.size > 12000) cache.clear();
    cache.set(value, translated);
    if(/[А-Яа-яЁё]{3}/.test(translated)&&missing.size<5000)missing.add(n);
    return translated;
  }
  function text(node) {
    if (!node.parentElement || node.parentElement.closest(excluded)) return;
    let state = textState.get(node);
    if (!state || node.nodeValue !== state.rendered) state = {source:node.nodeValue};
    const option=node.parentElement.closest('option');
    if (option && !option.hasAttribute('value')) option.setAttribute('value',option.value);
    const rendered = translate(state.source);
    if (node.nodeValue !== rendered) node.nodeValue = rendered;
    state.rendered = rendered; textState.set(node,state);
  }
  function attributes(el) {
    if (el.closest(excluded)) return;
    let states=attrState.get(el);if(!states){states={};attrState.set(el,states);}
    for(const name of ['title','placeholder','aria-label','alt']){
      const value=el.getAttribute(name);if(value===null)continue;
      let s=states[name];if(!s||value!==s.rendered)s={source:value};
      s.rendered=translate(s.source);if(value!==s.rendered)el.setAttribute(name,s.rendered);states[name]=s;
    }
  }
  function apply(root=document.body) {
    if(!root)return;
    if(root.nodeType===Node.TEXT_NODE){text(root);return;}
    if(root.nodeType===Node.ELEMENT_NODE){if(root.closest(excluded))return;attributes(root);}
    const walker=document.createTreeWalker(root,NodeFilter.SHOW_ELEMENT|NodeFilter.SHOW_TEXT,{
      acceptNode:n=>n.nodeType===Node.ELEMENT_NODE&&n.matches(excluded)?NodeFilter.FILTER_REJECT:NodeFilter.FILTER_ACCEPT
    });
    let n;while((n=walker.nextNode())){if(n.nodeType===Node.TEXT_NODE)text(n);else attributes(n);}
    addLoginPicker();
  }
  let scheduled=false;const pending=new Set();
  const observer=new MutationObserver(changes=>{
    for(const c of changes){
      if(c.type==='childList')for(const n of c.addedNodes)pending.add(n);
      else pending.add(c.target);
    }
    if(scheduled)return;scheduled=true;
    requestAnimationFrame(()=>{scheduled=false;const roots=[...pending];pending.clear();for(const r of roots)if(r.isConnected)apply(r);});
  });
  function setLanguage(next,persist=true){
    if(!LANGS.includes(next))return;
    if(VARS[next]&&!DICTS[next]){loadDict(next,()=>setLanguage(next,persist));return;}
    language=next;useDict(next);cache.clear();document.documentElement.lang=next;
    if(persist)try{localStorage.setItem(key,next);}catch(_){}
    observer.disconnect();apply(document.documentElement);
    const picker=document.getElementById('bfLanguage');if(picker)picker.value=next;
    observer.observe(document.documentElement,{subtree:true,childList:true,characterData:true,attributes:true,attributeFilter:['title','placeholder','aria-label','alt']});
    for(const frame of document.querySelectorAll('iframe'))try{frame.contentWindow.BlackFoxI18n?.setLanguage(next,false);}catch(_){}
    try{if(window.parent!==window)window.parent.BlackFoxI18n?.setLanguage(next,false);}catch(_){}
    document.dispatchEvent(new CustomEvent('blackfox:language',{detail:next}));
  }
  // Avoid parent/frame recursion while still synchronizing already open readers.
  const change=(next,persist=true)=>{if(next===language&&document.documentElement.lang===next)return;setLanguage(next,persist);};
  globalThis.BlackFoxI18n={t:translate,setLanguage:change,get language(){return language;},apply,missing};
  for(const name of ['alert','confirm','prompt']){
    const original=window[name];if(typeof original==='function')window[name]=function(message,...args){return original.call(window,translate(message),...args);};
  }
  addEventListener('storage',e=>{if(e.key===key&&e.newValue)change(e.newValue,false);});
  function start(){
    const select=document.createElement('select');select.id='bfLanguage';select.setAttribute('aria-label','Language / Язык');select.setAttribute('translate','no');
    select.innerHTML='<option value="ru">RU · Русский</option><option value="uk">UK · Українська</option><option value="en">EN · English</option>';
    select.style.cssText='width:auto;max-width:140px;min-height:32px;font:inherit;font-size:12px;padding:5px 8px;border:1px solid var(--border,#657080);border-radius:7px;background:var(--panel,#172032);color:var(--text,#eee)';
    select.addEventListener('change',()=>change(select.value));
    const host=document.querySelector('.topbar-right');
    if(host)host.prepend(select);
    else {select.style.cssText+=';position:fixed;right:12px;top:12px;z-index:10000';document.body.append(select);}
    setLanguage(language,false);
    // Login overlays can cover the hub header; keep a synchronized language control there.
    addLoginPicker();
  }
  function addLoginPicker(){
    const login=document.querySelector('#authOverlay .auth-card'),select=document.getElementById('bfLanguage');
    if(login&&select&&!document.getElementById('bfLoginLanguage')){
      const copy=select.cloneNode(true);copy.id='bfLoginLanguage';copy.value=language;copy.addEventListener('change',()=>change(copy.value));login.prepend(copy);
    }
    const copy=document.getElementById('bfLoginLanguage');if(copy)copy.value=language;
  }
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',start,{once:true});else start();
})();
