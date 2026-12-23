(() => {
  const $ = id => document.getElementById(id);
  const tauri = window.__TAURI__;
  const atlas = window.XTENDED_ATLAS;
  const sprite = new window.XtendedSprite(atlas, [$('icon'), $('large')]);
  const colors = ['#39d896','#32d9f6','#ff8322','#ff66ca','#ffcc31','#ff4556','#37eca2'];
  const controls = new Map();
  const motion = $('reduced');
  const media = matchMedia('(prefers-reduced-motion: reduce)');
  motion.checked = media.matches;
  let active = 'repouso';
  let busy = false;
  const sound = new window.XtendedSound(atlas, error => {
    $('notice').textContent = error.name === 'NotAllowedError'
      ? 'Clique em Repetir para liberar o áudio.'
      : 'Não foi possível reproduzir o áudio deste estado.';
    $('notice').hidden = false;
  });
  const settingsKey = 'xtended.sound.v1';
  try {
    const prefs = JSON.parse(localStorage.getItem(settingsKey));
    if (typeof prefs?.enabled === 'boolean') $('sound').checked = prefs.enabled;
    if (Number.isFinite(prefs?.volume)) $('volume').value = prefs.volume;
  } catch {}
  function configure() {
    const enabled = $('sound').checked;
    const volume = Number($('volume').value);
    $('level').textContent = volume + '%';
    $('volume').disabled = !enabled;
    sound.configure(enabled, volume / 100);
    $('notice').hidden = true;
    try { localStorage.setItem(settingsKey, JSON.stringify({enabled, volume})); } catch {}
  }
  $('sound').onchange = $('volume').oninput = configure;
  configure();
  function transition(id, force = false) {
    if (!controls.has(id) || (!force && active === id)) return;
    show(id);
    $('notice').hidden = true;
    sound.play(id);
  }

  function show(id) {
    if (!controls.has(id)) return;
    active = id;
    const state = atlas.animations[id];
    $('label').textContent = state.label;
    $('agent').title = 'Xtended • ' + state.label;
    document.documentElement.style.setProperty('--accent', colors[state.row]);
    for (const [key, button] of controls) button.setAttribute('aria-pressed', String(id === key));
    $('again').disabled = false;
    sprite.play(id, motion.checked);
  }

  async function panel(aberto) {
    if (busy) return;
    busy = true;
    try {
      if (tauri) await tauri.core.invoke('painel', { aberto });
      $('panel').hidden = !aberto;
      $('agent').setAttribute('aria-expanded', String(aberto));
      $('agent').setAttribute('aria-label', aberto ? 'Recolher Xtended' : 'Abrir Xtended');
    } finally { busy = false; }
  }

  for (const [id, state] of Object.entries(atlas.animations)) {
    const b = document.createElement('button');
    const dot = document.createElement('i');
    dot.style.backgroundColor = colors[state.row];
    b.append(dot, state.label);
    b.onclick = () => active === id ? transition(id, true) : tauri ? tauri.core.invoke('simular', { estado: id }) : transition(id);
    controls.set(id, b);
    $('options').append(b);
  }
  $('agent').onclick = () => panel($('panel').hidden);
  $('fold').onclick = () => panel(false);
  $('close').onclick = () => tauri ? tauri.window.getCurrentWindow().close() : panel(false);
  $('again').onclick = () => transition(active, true);
  motion.onchange = () => show(active);
  media.addEventListener('change', e => { motion.checked = e.matches; show(active); });
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') panel(false);
  });
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) sprite.stop();
    else show(active);
  });
  show(active);
  if (tauri) {
    tauri.event.listen('xtended:estado', e => transition(e.payload))
      .then(off => window.addEventListener('pagehide', off, { once: true }));
  } else {
    document.body.classList.add('preview');
    panel(true);
  }
})();
