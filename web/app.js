'use strict';

const $ = (s) => document.querySelector(s);
const MAX_LINES = 5000;
let instances = [];
let current = null;      // id de la instancia abierta
let stream = null;       // EventSource del log
let timer = null;
let appsKey = '';        // para volver a pedir las apps solo cuando algo cambió
let uploading = false;
let dismissed = {};      // avisos de operación ya cerrados, por instancia

// ---------- Utilidades ----------

function el(tag, props = {}, ...children) {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children.filter((c) => c !== null && c !== undefined));
  return node;
}

// Actividad de la persona: las consultas automáticas no mantienen viva la sesión, así
// se cierra tras 30 minutos sin uso aunque la pestaña quede abierta.
let lastInput = Date.now();
for (const ev of ['pointerdown', 'keydown', 'wheel', 'pointermove', 'touchstart']) {
  addEventListener(ev, () => { lastInput = Date.now(); }, { passive: true, capture: true });
}

async function api(path, method = 'GET', body, retried = false) {
  const options = { method, headers: { 'x-panel': '1' } };
  if (Date.now() - lastInput < 60_000) options.headers['x-active'] = '1';
  if (body !== undefined) {
    options.headers['content-type'] = 'application/json';
    options.body = JSON.stringify(body);
  }
  let res;
  try {
    res = await fetch('/api' + path, options);
  } catch {
    throw new Error('No hay conexión con el panel.');
  }
  const data = await res.json().catch(() => ({}));
  // Acción delicada: pide la contraseña otra vez y repite la petición.
  if (res.status === 403 && data.reauth && !retried) {
    if (!(await reauth())) throw Object.assign(new Error(''), { cancelled: true });
    return api(path, method, body, true);
  }
  if (res.status === 401 && path !== '/login') showLogin(data.error !== 'Inicia sesión.' ? data.error : '');
  if (!res.ok) throw new Error(data.error || `Error ${res.status}`);
  return data;
}

function toast(text) {
  const t = $('#toast');
  t.textContent = text;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => (t.hidden = true), 7000);
}

const attempt = (fn) => async (...args) => {
  try { await fn(...args); } catch (e) { if (!e.cancelled) toast(e.message); }
};

// Pide la contraseña antes de una acción delicada. Devuelve false si la persona cancela.
function reauth() {
  const d = $('#reauth-dialog'), form = $('#reauth-form'), error = form.querySelector('.form-error');
  form.reset();
  error.textContent = '';
  d.showModal();
  form.password.focus();
  return new Promise((done) => {
    let ok = false;
    form.onsubmit = async (e) => {
      e.preventDefault();
      error.textContent = '';
      const button = form.querySelector('.primary');
      button.disabled = true;
      try {
        await api('/me/confirm', 'POST', { password: form.password.value });
        ok = true;
        d.close();
      } catch (err) {
        error.textContent = err.message;
        form.password.select();
      }
      button.disabled = false;
    };
    d.addEventListener('close', () => { form.reset(); done(ok); }, { once: true });
  });
}

function size(bytes) {
  if (bytes == null) return 'Carpeta';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1048576) return `${(bytes / 1024).toFixed(0)} KB`;
  if (bytes < 1073741824) return `${(bytes / 1048576).toFixed(1)} MB`;
  return `${(bytes / 1073741824).toFixed(2)} GB`;
}

const date = (secs) => secs == null ? '' :
  new Date(secs * 1000).toLocaleString('es', { dateStyle: 'medium', timeStyle: 'short' });

// 20261225-073600-123 -> fecha legible
function stampDate(s, seconds = false) {
  const [, y, mo, d, h, mi, se] = s.match(/(\d{4})(\d\d)(\d\d)-(\d\d)(\d\d)(\d\d)/) || [];
  if (!y) return s;
  const at = new Date(y, mo - 1, d, h, mi, se);
  return seconds ? at.toLocaleString('es', { dateStyle: 'medium', timeStyle: 'medium' }) : date(at / 1000);
}

function uptime(s) {
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return d ? `${d} d ${h} h` : h ? `${h} h ${m} min` : m ? `${m} min` : `${s} s`;
}

// typed: { text, when } pide escribir ese texto para habilitar el botón; con when (una
// casilla), solo mientras esté marcada.
function ask(title, lines, yes, kind = 'primary', typed = null) {
  const d = $('#ask');
  d.querySelector('h3').textContent = title;
  const body = lines.map((l) => (typeof l === 'string' ? el('p', { textContent: l }) : l));
  const button = d.querySelector('[value=yes]');
  button.disabled = false;
  if (typed) {
    const input = el('input', { autocomplete: 'off', spellcheck: false, autocapitalize: 'off' });
    const label = el('label', { className: 'typed' }, el('span', {}, 'Escribe ', el('code', { textContent: typed.text }), ' para confirmar'), input);
    const sync = () => {
      const on = !typed.when || typed.when.checked;
      label.hidden = !on;
      button.disabled = on && input.value.trim() !== typed.text;
    };
    input.oninput = sync;
    typed.when?.addEventListener('change', sync);
    body.push(label);
    sync();
    if (!typed.when) setTimeout(() => input.focus());
  }
  d.querySelector('.ask-body').replaceChildren(...body);
  button.textContent = yes;
  button.className = kind;
  d.returnValue = 'no';
  d.showModal();
  return new Promise((done) => d.addEventListener('close', () => done(d.returnValue === 'yes'), { once: true }));
}

// ---------- Sesión ----------

function showLogin(reason = '') {
  if (reason) $('#login-form .form-error').textContent = reason;
  clearTimeout(timer);
  closeLog();
  document.querySelectorAll('dialog[open]').forEach((d) => d.close());
  $('#panel').hidden = true;
  $('#login').hidden = false;
  setView('home');
  $('#login input').focus();
}

$('#login-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const form = e.target, error = form.querySelector('.form-error'), button = form.querySelector('button');
  error.textContent = '';
  button.disabled = true;
  try {
    await api('/login', 'POST', { username: form.username.value.trim(), password: form.password.value });
    form.reset();
    $('#login').hidden = true;
    current = null;
    await start();
  } catch (err) {
    error.textContent = err.message;
  }
  button.disabled = false;
});

$('#logout').onclick = attempt(async () => {
  const busy = instances.some((i) => i.op && i.op.running);
  const lines = ['Tendrás que escribir la contraseña para volver a entrar. Los Tomcat siguen encendidos.'];
  if (busy) lines.push('Hay una operación en curso. Seguirá en el servidor aunque salgas.');
  if (!(await ask('¿Salir del panel?', lines, 'Salir', 'danger solid'))) return;
  await api('/logout', 'POST');
  showLogin();
});

// ---------- Mi cuenta y usuarios del panel ----------

let me = null;
const ROLE_NAMES = { viewer: 'Solo lectura', operator: 'Operador', admin: 'Admin' };
const can = (role) => ['viewer', 'operator', 'admin'].indexOf(me?.role) >= ['viewer', 'operator', 'admin'].indexOf(role);
// Marca un botón creado desde JS con el rol mínimo que necesita.
const need = (role, node) => { node.dataset.need = role; return node; };

async function loadMe() {
  me = await api('/me');
  document.body.dataset.role = me.role;
  $('#me').replaceChildren(
    el('span', { className: 'avatar', ariaHidden: 'true', textContent: me.username.slice(0, 1).toUpperCase() }),
    el('span', { className: 'me-text' }, el('strong', { textContent: me.username }), el('small', { textContent: me.role_name })),
  );
  $('#me-name').textContent = me.username;
  $('#me-avatar').textContent = me.username.slice(0, 1).toUpperCase();
  $('#me-detail').textContent = `Rol ${me.role_name}`;
  $('#about-version').textContent = `Versión ${me.version}`;
  // Si la sección abierta de Configuración ya no está permitida, vuelve a General.
  if (view === 'config' && !sectionAllowed(section)) showSection('general');
  // Si la pestaña abierta ya no está permitida, vuelve a Aplicaciones.
  const tab = document.querySelector('[role=tab][aria-selected=true]');
  if (tab?.dataset.need && !can(tab.dataset.need)) showTab('apps');
}

// Arranque y vuelta de un inicio de sesión: primero quién soy; con contraseña temporal,
// hay que cambiarla antes de ver el panel.
async function start() {
  try { await loadMe(); } catch { return; }
  if (me.must_change) { openPassword(true); return; }
  await refresh();
  const m = location.hash.match(/^#config\/(\w+)/);
  if (m) openConfig(m[1]);
  else if (view === 'home') setView('home');
  if (!me.toured && !m) startTour();
}

// ---------- Tour de bienvenida ----------
// La primera vez que alguien entra, unos pasos por las partes del panel. Se adapta al rol y a
// lo que hay en pantalla: un paso cuyo elemento no se ve, se salta.
const visible = (node) => !!node && node.getClientRects().length > 0 && getComputedStyle(node).visibility !== 'hidden';

function tourSteps() {
  const admin = me?.role === 'admin', operator = can('operator');
  const any = instances.length > 0;
  return [
    { title: `Te damos la bienvenida, ${me.username}`, text: 'Tomcat Panel administra tus Tomcat desde el navegador: iniciarlos y detenerlos, desplegar WAR sin reiniciar, ver la consola y cambiar su configuración. Te mostramos dónde está cada cosa; son unos pocos pasos.' },
    { at: '#home-link', title: 'Inicio', text: 'Todas las instancias de un vistazo: su estado, sus puertos, la memoria y lo último que pasó.' },
    { at: '#resources-link', title: 'Recursos', text: 'La CPU y la memoria de todas las instancias en gráficas, para compararlas. Cada instancia tiene además su pestaña Métricas.' },
    any
      ? { at: '#list', title: 'Tus instancias', text: 'Elige una para entrar. Adentro están sus pestañas: Aplicaciones para desplegar y restaurar WAR, Consola para ver los logs en vivo, Usuarios de Tomcat, Ajustes (puertos, memoria, variables) y Archivos de configuración.' }
      : { at: '#list', title: 'Tus instancias', text: admin ? 'Todavía no hay ninguna. Cuando agregues una, aparecerá aquí.' : 'Todavía no hay ninguna que puedas ver. Un administrador puede darte acceso.' },
    admin && { at: '#add', title: 'Agregar instancia', text: 'Crea un Tomcat nuevo desde una versión que el panel descarga de Apache, con puertos libres y acceso al Manager ya configurado. También puedes registrar uno que ya tengas instalado.' },
    any && { at: '#home-cards .inst-card', title: 'Cada instancia', text: operator ? 'Su estado y sus datos principales. Con Abrir entras a ella; ahí están Iniciar, Detener y Reiniciar.' : 'Su estado y sus datos principales. Con Abrir entras a ella para ver sus apps y su consola.' },
    { at: '.home-activity', title: admin ? 'Actividad reciente' : 'Tu actividad reciente', text: admin ? 'Lo último que se hizo en el panel: quién, qué y con qué resultado. El historial completo está en Configuración.' : 'Lo último que hiciste en el panel. Tu historial completo está en Configuración.' },
    { at: '#settings', title: 'Configuración', text: admin ? 'Tu cuenta y el tema claro u oscuro. Como administrador, también los usuarios del panel, las versiones de Tomcat, las alertas (correo y webhook) y el historial.' : 'Tu cuenta, el tema claro u oscuro y tu historial.' },
    { at: '#me', title: 'Tu sesión', text: 'La sesión se cierra tras 30 minutos sin actividad. Las acciones delicadas, como detener Tomcat, te piden la contraseña otra vez.' },
    { title: 'Listo', text: 'Ya puedes empezar. Si quieres volver a ver este recorrido, está en Configuración → General.' },
  ].filter(Boolean);
}

let tour = null;
function startTour() {
  if (view !== 'home') { view = 'home'; setView('home'); }
  tour = { steps: tourSteps(), at: 0, before: document.activeElement };
  $('#tour').hidden = false;
  document.body.classList.add('touring');
  showTourStep(0, 1);
}

function showTourStep(n, dir) {
  const steps = tour.steps;
  // Un paso cuyo elemento no se ve (por ejemplo, en una pantalla angosta) se salta.
  while (n > 0 && n < steps.length - 1 && steps[n].at && !visible($(steps[n].at))) n += dir;
  tour.at = n;
  const step = steps[n], target = step.at ? $(step.at) : null;
  $('#tour-step').textContent = `${n + 1} de ${steps.length}`;
  $('#tour-title').textContent = step.title;
  $('#tour-text').textContent = step.text;
  $('#tour-prev').hidden = n === 0;
  $('#tour-next').textContent = n === steps.length - 1 ? 'Empezar' : n === 0 ? 'Comenzar' : 'Siguiente';
  $('#tour-skip').hidden = n === steps.length - 1;
  placeTour(target);
  $('#tour-next').focus();
}

// El hueco ilumina el elemento; la tarjeta va al lado donde haya lugar.
function placeTour(target) {
  const hole = $('.tour-hole'), card = $('.tour-card');
  if (!target) {
    hole.classList.add('none');
    card.style.left = `${Math.max(16, (innerWidth - card.offsetWidth) / 2)}px`;
    card.style.top = `${Math.max(16, (innerHeight - card.offsetHeight) / 2)}px`;
    return;
  }
  target.scrollIntoView({ block: 'nearest' });
  const r = target.getBoundingClientRect(), pad = 6;
  hole.classList.remove('none');
  Object.assign(hole.style, { left: `${r.left - pad}px`, top: `${r.top - pad}px`, width: `${r.width + pad * 2}px`, height: `${r.height + pad * 2}px` });
  const w = card.offsetWidth, h = card.offsetHeight, gap = 16;
  let left, top;
  if (r.right + gap + w < innerWidth - 8) { left = r.right + gap; top = r.top; }
  else if (r.bottom + gap + h < innerHeight - 8) { left = r.left; top = r.bottom + gap; }
  else if (r.top - gap - h > 8) { left = r.left; top = r.top - gap - h; }
  else { left = (innerWidth - w) / 2; top = (innerHeight - h) / 2; }
  card.style.left = `${Math.min(Math.max(8, left), innerWidth - w - 8)}px`;
  card.style.top = `${Math.min(Math.max(8, top), innerHeight - h - 8)}px`;
}

function endTour() {
  if (!tour) return;
  const back = tour.before;
  tour = null;
  $('#tour').hidden = true;
  document.body.classList.remove('touring');
  if (me && !me.toured) { me.toured = true; api('/me/tour', 'POST').catch(() => {}); }
  if (back?.isConnected) back.focus();
}

$('#tour-next').onclick = () => (tour.at === tour.steps.length - 1 ? endTour() : showTourStep(tour.at + 1, 1));
$('#tour-prev').onclick = () => showTourStep(tour.at - 1, -1);
$('#tour-skip').onclick = endTour;
$('#tour-again').onclick = () => startTour();
$('#tour').addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { e.preventDefault(); endTour(); }
  else if (e.key === 'ArrowRight' && tour.at < tour.steps.length - 1) showTourStep(tour.at + 1, 1);
  else if (e.key === 'ArrowLeft' && tour.at > 0) showTourStep(tour.at - 1, -1);
  else if (e.key === 'Tab') {
    // El foco se queda en la tarjeta mientras dura el tour.
    const items = [...$('.tour-card').querySelectorAll('button')].filter((b) => !b.hidden);
    const i = items.indexOf(document.activeElement);
    e.preventDefault();
    items[(i + (e.shiftKey ? items.length - 1 : 1)) % items.length].focus();
  }
});
addEventListener('resize', () => { if (tour) placeTour(tour.steps[tour.at].at ? $(tour.steps[tour.at].at) : null); });

function openPassword(forced) {
  const form = $('#password-form');
  form.reset();
  form.querySelector('.form-error').textContent = '';
  $('#password-why').hidden = !forced;
  $('#password-cancel').hidden = forced;
  $('#password-logout').hidden = !forced;
  $('#password-dialog').dataset.forced = forced ? '1' : '';
  $('#password-dialog').showModal();
  form.current.focus();
}
// Con contraseña temporal no se puede cerrar el diálogo con Escape.
$('#password-dialog').addEventListener('cancel', (e) => { if ($('#password-dialog').dataset.forced) e.preventDefault(); });
$('#my-password').onclick = () => openPassword(false);
$('#password-logout').onclick = attempt(async () => {
  $('#password-dialog').dataset.forced = '';
  await api('/logout', 'POST');
  showLogin();
});
$('#password-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const form = e.target, error = form.querySelector('.form-error');
  error.textContent = '';
  if (form.new.value !== form.repeat.value) { error.textContent = 'Las contraseñas nuevas no coinciden.'; return; }
  try {
    await api('/me/password', 'POST', { current: form.current.value, new: form.new.value });
  } catch (err) { error.textContent = err.message; return; }
  const forced = !!$('#password-dialog').dataset.forced;
  $('#password-dialog').dataset.forced = '';
  $('#password-dialog').close();
  toast('Contraseña cambiada.');
  if (forced) start();
});

// Muestra una contraseña temporal una sola vez, con botón para copiarla.
function showSecret(title, who, password) {
  const code = el('code', { textContent: password });
  const copy = el('button', { type: 'button', textContent: 'Copiar' });
  copy.onclick = async () => {
    try { await navigator.clipboard.writeText(password); copy.textContent = 'Copiada'; } catch {
      getSelection().selectAllChildren(code); copy.textContent = 'Selecciónala y cópiala';
    }
  };
  // Aquí no hay nada que cancelar: solo «Listo».
  const no = $('#ask [value=no]');
  no.hidden = true;
  return ask(title, [
    `Contraseña temporal de ${who}. Pásasela por un medio seguro: al entrar tendrá que elegir una propia.`,
    el('div', { className: 'secret' }, code, copy),
    'No se volverá a mostrar.',
  ], 'Listo').finally(() => { no.hidden = false; });
}

const loadAccounts = attempt(async () => {
  const rows = await api('/panel-users');
  $('#account-rows').replaceChildren(...rows.map((u) => {
    const role = el('select', { ariaLabel: `Rol de ${u.username}` },
      ...Object.entries(ROLE_NAMES).map(([v, t]) => el('option', { value: v, textContent: t, selected: v === u.role })));
    role.onchange = attempt(async () => {
      try { await api(`/panel-users/${encodeURIComponent(u.username)}`, 'PUT', { role: role.value }); toast(`${u.username} ahora es ${ROLE_NAMES[role.value]}.`); }
      finally { loadAccounts(); if (u.me) loadMe(); }
    });
    const state = [];
    if (u.disabled) state.push('Desactivada');
    else if (u.must_change) state.push('Contraseña temporal');
    state.push(u.sessions ? `${u.sessions} ${u.sessions === 1 ? 'sesión abierta' : 'sesiones abiertas'}` : 'Sin sesiones');
    const actions = el('div', { className: 'row-actions' });
    if (u.me) actions.append(el('span', { className: 'muted', textContent: 'Tú' }));
    else {
      if (u.disabled) actions.append(el('button', { textContent: 'Activar', onclick: () => setActive(u.username, true) }));
      actions.append(dropMenu('Acciones ▾', `Acciones de ${u.username}`, (item) => [
        item('Restablecer contraseña…', () => resetAccount(u.username), { disabled: u.disabled, title: u.disabled ? 'Actívalo antes.' : '' }),
        ...(u.disabled ? [] : [item('Desactivar…', () => setActive(u.username, false))]),
        item('Borrar…', () => deleteAccount(u.username), { className: 'danger' }),
      ]));
    }
    return el('tr', { className: u.disabled ? 'off' : '' }, el('td', { textContent: u.username }), el('td', {}, role), el('td', { textContent: state.join(' · ') }), el('td', {}, actions));
  }));
});
$('#account-add').onclick = attempt(async () => {
  const name = el('input', { placeholder: 'ana.perez', autocomplete: 'off', spellcheck: false, autocapitalize: 'off' });
  const role = el('select', {}, ...Object.entries(ROLE_NAMES).map(([v, t]) => el('option', { value: v, textContent: t, selected: v === 'operator' })));
  if (!(await ask('Agregar usuario del panel', [
    el('label', {}, 'Usuario', name),
    el('label', {}, 'Rol', role),
    'El panel genera una contraseña temporal; al entrar, el usuario elige la suya.',
  ], 'Agregar'))) return;
  const r = await api('/panel-users', 'POST', { username: name.value.trim(), role: role.value });
  await loadAccounts();
  await showSecret('Usuario creado', name.value.trim(), r.password);
});
const resetAccount = attempt(async (name) => {
  if (!(await ask(`¿Restablecer la contraseña de ${name}?`, [
    'Se genera una contraseña temporal y se cierran sus sesiones abiertas.',
  ], 'Restablecer', 'warning solid'))) return;
  const r = await api(`/panel-users/${encodeURIComponent(name)}/reset`, 'POST');
  await loadAccounts();
  await showSecret('Contraseña restablecida', name, r.password);
});
const setActive = attempt(async (name, active) => {
  if (!active && !(await ask(`¿Desactivar a ${name}?`, [
    'No podrá entrar al panel y se cierran sus sesiones abiertas. Conserva su rol: puedes activarlo cuando quieras.',
  ], 'Desactivar', 'warning solid'))) return;
  await api(`/panel-users/${encodeURIComponent(name)}/active`, 'PUT', { active });
  toast(active ? `${name} puede volver a entrar.` : `${name} desactivado.`);
  loadAccounts();
});
const deleteAccount = attempt(async (name) => {
  if (!(await ask(`¿Borrar el usuario ${name}?`, [
    'Ya no podrá entrar al panel y se cierran sus sesiones. Lo que hizo sigue en el historial.',
    'Si solo quieres que deje de entrar por un tiempo, mejor desactívalo: conserva su rol.',
  ], 'Borrar', 'danger solid', { text: name }))) return;
  await api(`/panel-users/${encodeURIComponent(name)}`, 'DELETE');
  toast(`${name} borrado.`);
  loadAccounts();
});

// ---------- Tema ----------

function applyTheme(theme) {
  const root = document.documentElement;
  if (theme === 'system') delete root.dataset.theme;
  else root.dataset.theme = theme;
  try {
    if (theme === 'system') localStorage.removeItem('theme');
    else localStorage.setItem('theme', theme);
  } catch {}
}

document.querySelectorAll('[name=theme]').forEach((r) => (r.onchange = () => applyTheme(r.value)));

// ---------- Configuración: una página propia, con secciones ----------

let view = 'home';        // 'home', 'instances' o 'config'
let before = 'home';      // a dónde vuelve «Volver» desde Configuración
let section = 'general';
const SECTIONS = ['general', 'accounts', 'versions', 'audit', 'alerts', 'tokens', 'transfer'];
const sectionAllowed = (name) => {
  const need = document.querySelector(`[data-section=${name}]`)?.dataset.need;
  return SECTIONS.includes(name) && (!need || can(need));
};

// Cambia la vista principal: inicio, detalle de una instancia o configuración.
function setView(next) {
  if (next === 'config' && view !== 'config') before = view;
  view = next;
  if (next !== 'config') {
    clearTimeout(versionsTimer); clearTimeout(javaTimer);
    // Con el inicio de sesión a la vista se conserva, para volver ahí después de entrar.
    if (location.hash.startsWith('#config') && !$('#panel').hidden) history.replaceState(null, '', location.pathname + location.search);
  }
  if (next === 'home') homeAuditAt = 0;
  if (next === 'resources') { if (!$('#panel').hidden) setTimeout(loadUsage); } else clearTimeout(usageTimer);
  $('#config').hidden = next !== 'config';
  for (const [b, v] of [[$('#settings'), 'config'], [$('#home-link'), 'home'], [$('#resources-link'), 'resources']]) {
    if (v === next) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
  }
  if (!$('#panel').hidden) render();
}

async function openConfig(name = section) {
  if (view === 'instances' && !(await leaveConf())) return;
  setView('config');
  showSection(sectionAllowed(name) ? name : 'general');
}

async function openHome() {
  if (view === 'instances' && !(await leaveConf())) return;
  setView('home');
}

async function openResources() {
  if (view === 'instances' && !(await leaveConf())) return;
  setView('resources');
}

// ---------- Recursos: consumo de todas las instancias ----------

let usage = null, usageTimer = null;
// Paleta categórica validada (claro y oscuro); el color sigue a la instancia por su lugar en
// la lista, no por cuánto consume. Desde la séptima van juntas en «Otras».
const SERIES = 6;

async function loadUsage() {
  clearTimeout(usageTimer);
  // Solo con la sesión iniciada y en Recursos: si no, una respuesta 401 volvería a pedirlo sin fin.
  if (view !== 'resources' || $('#panel').hidden) return;
  try {
    usage = await api(`/metrics/overview?hours=${document.querySelector('[name=home-range]:checked').value}`);
    drawUsage();
  } catch { /* Se reintenta en la próxima vuelta. */ }
  if (view === 'resources' && !$('#panel').hidden) usageTimer = setTimeout(loadUsage, 15000);
}
document.querySelectorAll('[name=home-range]').forEach((r) => (r.onchange = loadUsage));

// Las series: una por instancia hasta SERIES, y el resto sumado en «Otras».
function usageSeries() {
  const list = usage.instances.map((s, n) => ({ ...s, slot: n }));
  if (list.length <= SERIES) return list.map((s) => ({ name: s.name, ids: [s.id], cls: `s${s.slot + 1}`, points: s.points }));
  const head = list.slice(0, SERIES - 1).map((s) => ({ name: s.name, ids: [s.id], cls: `s${s.slot + 1}`, points: s.points }));
  const rest = list.slice(SERIES - 1), sum = new Map();
  for (const s of rest) for (const [t, c, m] of s.points) { const v = sum.get(t) ?? [t, 0, 0]; v[1] += c; v[2] += m; sum.set(t, v); }
  head.push({ name: `Otras (${rest.length})`, ids: rest.map((s) => s.id), cls: 'other', points: [...sum.values()].sort((a, b) => a[0] - b[0]) });
  return head;
}

function drawUsage() {
  const d = usage, box = $('#home-usage');
  const any = d.instances.some((s) => s.points.length);
  $('#resources-empty').hidden = any;
  box.hidden = !any;
  const since = Math.max(d.since, d.now - d.hours * 3600);
  $('#home-usage-hint').textContent = `${d.cpus} ${d.cpus === 1 ? 'núcleo' : 'núcleos'} y ${size(d.total_mem)} en el servidor.`
    + (d.since > d.now - d.hours * 3600 ? ` El historial empieza a las ${hhmm(d.since)}.` : '');
  const series = usageSeries();
  $('#usage-legend').replaceChildren(...series.map((s) => el('li', {}, el('span', { className: `swatch ${s.cls}`, ariaHidden: 'true' }), s.name)));
  if (!any) return;
  const times = [...new Set(series.flatMap((s) => s.points.map((p) => p[0])))].sort((a, b) => a - b);
  const at = series.map((s) => new Map(s.points.map((p) => [p[0], p])));
  const fresh = (t) => d.now - t <= Math.max(d.step, 15) * 3;
  const last = times.at(-1);
  // Memoria apilada: el total del grupo en cada momento.
  const totals = times.map((t) => at.reduce((sum, m) => sum + (m.get(t)?.[2] ?? 0), 0));
  const stat = (box, items) => box.replaceChildren(...items.map(([k, v]) => el('span', {}, el('small', { textContent: k }), el('strong', { textContent: v }))));
  stat($('#usage-mem .chart-stats'), [['Ahora', fresh(last) ? size(totals.at(-1)) : '—'], ['Máximo', size(Math.max(...totals))], ['Servidor', size(d.total_mem)]]);
  const cpuNow = at.reduce((sum, m) => sum + (m.get(last)?.[1] ?? 0), 0);
  const cpuPeak = Math.max(...times.map((t) => at.reduce((sum, m) => sum + (m.get(t)?.[1] ?? 0), 0)));
  stat($('#usage-cpu .chart-stats'), [['Ahora', fresh(last) ? pct(cpuNow) : '—'], ['Máximo', pct(cpuPeak)]]);
  const MB = 1048576, wantMb = Math.max(...totals) * 1.2 / MB;
  const memTop = (wantMb >= 1024 ? niceTop(wantMb / 1024) * 1024 : niceTop(Math.max(wantMb, 1))) * MB;
  const memAxis = (v) => v >= 1024 * MB ? `${+(v / 1024 / MB).toFixed(2)} GB` : `${+(v / MB).toFixed(0)} MB`;
  drawMulti($('#usage-mem .chart'), series, times, at, 2, { stack: true, from: since, to: d.now, top: memTop, label: size, axis: memAxis, step: d.step, name: 'Memoria por instancia' });
  const cpuMax = Math.max(...series.flatMap((s) => s.points.map((p) => p[1])), 0);
  drawMulti($('#usage-cpu .chart'), series, times, at, 1, { from: since, to: d.now, top: Math.min(100, niceTop(Math.max(10, cpuMax * 1.2))), label: pct, axis: (v) => `${+v.toFixed(1)} %`, step: d.step, name: 'CPU por instancia' });
  if ($('#usage-table').open) fillUsageTable();
}

function drawMulti(box, series, times, at, col, o) {
  const W = Math.max(280, box.clientWidth), H = 200, L = 62, R = 12, T = 12, B = 24;
  // Los tiempos vienen redondeados al tramo: el primero puede caer antes del inicio.
  const x = (t) => L + Math.max(0, (t - o.from) / Math.max(1, o.to - o.from)) * (W - L - R);
  const y = (v) => T + (1 - Math.min(v, o.top) / o.top) * (H - T - B);
  const s = svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, class: 'chart-svg' });
  for (const f of [0, 0.5, 1]) {
    const yy = y(o.top * f);
    s.append(svg('line', { x1: L, x2: W - R, y1: yy, y2: yy, class: f === 0 ? 'chart-base' : 'chart-grid-line' }));
    const t = svg('text', { x: L - 8, y: yy + 4, class: 'chart-axis', 'text-anchor': 'end' }); t.textContent = o.axis(o.top * f); s.append(t);
  }
  const span = o.to - o.from, every = span <= 3600 ? 900 : span <= 6 * 3600 ? 3600 : 4 * 3600;
  for (let t = Math.ceil(o.from / every) * every; t <= o.to; t += every) {
    const tx = svg('text', { x: x(t), y: H - 6, class: 'chart-axis', 'text-anchor': 'middle' }); tx.textContent = hhmm(t); s.append(tx);
  }
  // Tramos seguidos sin huecos (todas apagadas = hueco).
  const gap = Math.max(o.step, 15) * 2.5, runs = [];
  times.forEach((t, i) => { if (!i || t - times[i - 1] > gap) runs.push([]); runs.at(-1).push(t); });
  const val = (n, t) => at[n].get(t)?.[col] ?? 0;
  if (o.stack) {
    for (const run of runs) {
      let below = run.map(() => 0);
      series.forEach((ser, n) => {
        const top = run.map((t, i) => below[i] + val(n, t));
        if (top.every((v, i) => v === below[i])) { below = top; return; }
        const up = run.map((t, i) => `${i ? 'L' : 'M'}${x(t).toFixed(1)},${y(top[i]).toFixed(1)}`).join('');
        const down = run.map((t, i) => `L${x(t).toFixed(1)},${y(below[i]).toFixed(1)}`).reverse().join('');
        s.append(svg('path', { d: `${up}${down}Z`, class: `stack-area ${ser.cls}` }));
        below = top;
      });
    }
  } else {
    series.forEach((ser, n) => {
      for (const run of runs) {
        const has = run.filter((t) => at[n].has(t));
        if (!has.length) continue;
        let d = '', prev = null;
        for (const t of has) { d += `${prev != null && t - prev <= gap ? 'L' : 'M'}${x(t).toFixed(1)},${y(val(n, t)).toFixed(1)}`; prev = t; }
        s.append(svg('path', { d, class: `multi-line ${ser.cls}` }));
      }
    });
  }
  const cross = svg('line', { y1: T, y2: H - B, class: 'chart-cross', visibility: 'hidden' });
  const tip = el('div', { className: 'chart-tip multi', hidden: true });
  const hit = svg('rect', { x: L, y: T, width: W - L - R, height: H - T - B, fill: 'transparent' });
  s.append(cross, hit);
  hit.addEventListener('pointermove', (e) => {
    const r = s.getBoundingClientRect(), px = (e.clientX - r.left) * (W / r.width);
    let best = times[0];
    for (const t of times) if (Math.abs(x(t) - px) < Math.abs(x(best) - px)) best = t;
    const bx = x(best);
    cross.setAttribute('x1', bx); cross.setAttribute('x2', bx); cross.setAttribute('visibility', 'visible');
    const rows = series.map((ser, n) => [ser, at[n].get(best)]).filter(([, p]) => p);
    const total = rows.reduce((sum, [, p]) => sum + p[col], 0);
    tip.replaceChildren(el('small', { textContent: hhmm(best) }),
      ...(o.stack ? [el('strong', { textContent: `Total ${o.label(total)}` })] : []),
      ...rows.slice().reverse().map(([ser, p]) => el('span', { className: 'tip-row' }, el('span', { className: `swatch ${ser.cls}`, ariaHidden: 'true' }), `${ser.name}: ${o.label(p[col])}`)));
    tip.hidden = false;
    tip.style.left = `${Math.min(Math.max((bx / W) * r.width, 90), r.width - 90)}px`;
    tip.style.top = `${(T / H) * r.height}px`;
  });
  hit.addEventListener('pointerleave', () => { cross.setAttribute('visibility', 'hidden'); tip.hidden = true; });
  box.setAttribute('aria-label', `${o.name} de ${hhmm(o.from)} a ${hhmm(o.to)}. Los valores de cada instancia están en la tabla de abajo.`);
  box.replaceChildren(s, tip);
}

function fillUsageTable() {
  const d = usage;
  $('#usage-table tbody').replaceChildren(...d.instances.map((s) => {
    const last = s.points.at(-1), on = last && d.now - last[0] <= Math.max(d.step, 15) * 3;
    const max = (c) => s.points.length ? Math.max(...s.points.map((p) => p[c])) : null;
    return el('tr', {}, el('td', { textContent: s.name }),
      el('td', { className: 'num', textContent: on ? pct(last[1]) : '—' }), el('td', { className: 'num', textContent: max(1) != null ? pct(max(1)) : '—' }),
      el('td', { className: 'num', textContent: on ? size(last[2]) : '—' }), el('td', { className: 'num', textContent: max(2) != null ? size(max(2)) : '—' }));
  }));
}
$('#usage-table').addEventListener('toggle', () => { if ($('#usage-table').open) fillUsageTable(); });
new ResizeObserver(() => { if (view === 'resources' && usage) drawUsage(); }).observe($('#resources'));


function closeConfig() {
  if (view === 'config') setView(before);
}

function showSection(name) {
  section = name;
  if (name !== 'versions') { clearTimeout(versionsTimer); clearTimeout(javaTimer); }
  document.querySelectorAll('[data-section]').forEach((b) => {
    if (b.dataset.section === name) b.setAttribute('aria-current', 'page'); else b.removeAttribute('aria-current');
  });
  document.querySelectorAll('[data-panel]').forEach((p) => { p.hidden = p.dataset.panel !== name; });
  history.replaceState(null, '', `#config/${name}`);
  if (name === 'general') {
    const now = document.documentElement.dataset.theme || 'system';
    document.querySelector(`[name=theme][value=${now}]`).checked = true;
  }
  if (name === 'accounts') loadAccounts();
  if (name === 'versions') openVersions();
  if (name === 'audit') loadAudit();
  if (name === 'alerts') loadAlerts();
  if (name === 'transfer') resetImport();
  if (name === 'tokens') loadTokens();
}

// ---------- Alertas ----------
const alertsForm = $('#alerts-form');
// Lo guardado que el navegador no ve: la contraseña SMTP, la URL del webhook y el token del bot.
let alertsSaved = { password: false, url: false, urlHost: '' };

const WEBHOOK_HELP = {
  slack: 'En Slack: una app con «Incoming Webhooks», o «Agregar un webhook entrante» en el canal. La URL empieza con https://hooks.slack.com/services/.',
  teams: 'En el canal de Teams: Flujos de trabajo → «Enviar alertas webhook a un canal» (o un flujo con el desencadenador «Al recibir una solicitud de webhook de Teams»). Los webhooks viejos de conectores (webhook.office.com) ya no funcionan.',
  json: 'El panel manda un POST con JSON: source, event (down, start, deploy, disk o test), instance, title, text, host y time.',
};

const loadAlerts = attempt(async () => {
  const a = await api('/alerts');
  const f = alertsForm;
  f.email.checked = a.email;
  f.host.value = a.smtp.host; f.port.value = a.smtp.port; f.security.value = a.smtp.security;
  f.username.value = a.smtp.username; f.from.value = a.smtp.from;
  f.recipients.value = a.recipients.join('\n');
  f.webhook_enabled.checked = a.webhook.enabled;
  f.webhook_kind.value = a.webhook.kind;
  alertsSaved = { password: a.smtp.password_set, url: a.webhook.url_set, urlHost: a.webhook.url_host };
  for (const k of ['password', 'webhook_url']) f[k].value = '';
  f.password.placeholder = alertsSaved.password ? 'Guardada; escribe otra para cambiarla' : '';
  f.webhook_url.placeholder = alertsSaved.url ? `Guardada (${alertsSaved.urlHost}); escribe otra para cambiarla` : 'https://…';
  for (const k of ['down', 'start', 'deploy', 'disk']) f[k].checked = a.events[k];
  f.disk_percent.value = a.disk_percent;
  $('#alerts-enabled').checked = a.enabled;
  f.querySelector('.form-error').textContent = '';
  for (const p of f.querySelectorAll('.channel-error')) p.textContent = '';
  syncAlerts();
});

// Lo que le falta a cada canal, igual que lo revisa el servidor.
function channelMissing(channel) {
  const f = alertsForm, has = (k) => !!f[k].value.trim();
  if (channel === 'email') return has('host') && has('from') && has('recipients') ? '' : 'el servidor SMTP, el remitente o algún destinatario';
  return has('webhook_url') || alertsSaved.url ? '' : 'la URL del webhook';
}
const CHANNELS = [['email', 'email', 'correo'], ['webhook', 'webhook_enabled', 'webhook']];

function syncAlerts() {
  const f = alertsForm;
  $('#alerts-plain').hidden = f.security.value !== 'none';
  f.password.disabled = !f.username.value.trim();
  f.disk_percent.disabled = !f.disk.checked;
  $('#webhook-help').textContent = WEBHOOK_HELP[f.webhook_kind.value];
  // Sin un canal activo y completo no hay cómo avisar: no se puede encender (sí apagar).
  const on = CHANNELS.filter(([, box]) => f[box].checked);
  const incomplete = on.find(([c]) => channelMissing(c));
  const sw = $('#alerts-enabled');
  sw.disabled = (!on.length || !!incomplete) && !sw.checked;
  const why = !sw.disabled ? '' : !on.length
    ? 'Para activarlas, elige al menos un canal: correo o webhook.'
    : `Para enviar por ${incomplete[2]} falta ${channelMissing(incomplete[0])}.`;
  sw.closest('label').title = why;
  $('#alerts-missing').textContent = why;
  $('#alerts-missing').hidden = !why;
  for (const [c, box] of CHANNELS) {
    const [text, kind] = channelStatus(c, f[box].checked);
    const status = f.querySelector(`.channel[data-channel=${c}] .channel-status`);
    status.textContent = text;
    status.className = `channel-status ${kind}`;
  }
}

// La línea bajo el nombre de cada canal: a dónde avisa, o qué le falta.
function channelStatus(channel, on) {
  const f = alertsForm, missing = channelMissing(channel);
  if (missing) return on ? [`Falta ${missing}`, 'warn'] : ['Sin configurar', ''];
  let where;
  if (channel === 'email') {
    const to = f.recipients.value.split(/[\n,;]/).map((r) => r.trim()).filter(Boolean);
    where = `A ${to[0]}${to.length > 1 ? ` y ${to.length - 1} más` : ''}`;
  } else {
    const kind = f.webhook_kind.selectedOptions[0]?.textContent.split(' (')[0];
    const host = (() => { try { return new URL(f.webhook_url.value).host; } catch { return alertsSaved.urlHost; } })();
    where = `${kind}${host ? ` · ${host}` : ''}`;
  }
  return on ? [where, 'on'] : [`${where} · sin activar`, ''];
}

// Activar un canal al que le falta algo lo abre, para completarlo ahí mismo.
for (const [c, box] of CHANNELS) {
  alertsForm[box].addEventListener('change', (e) => {
    if (e.target.checked && channelMissing(c)) e.target.closest('.channel').open = true;
  });
}

// Al cambiar el cifrado, el puerto de siempre para ese tipo (si no se había cambiado a mano).
alertsForm.security.onchange = () => {
  const ports = { starttls: '587', tls: '465', none: '25' }, f = alertsForm;
  if (Object.values(ports).includes(f.port.value)) f.port.value = ports[f.security.value];
  syncAlerts();
};
alertsForm.addEventListener('input', syncAlerts);
alertsForm.addEventListener('change', syncAlerts);

function alertsBody() {
  const f = alertsForm;
  return {
    enabled: $('#alerts-enabled').checked,
    email: f.email.checked,
    smtp: { host: f.host.value, port: Number(f.port.value) || 0, security: f.security.value, username: f.username.value, password: f.password.value, from: f.from.value },
    recipients: f.recipients.value.split(/[\n,;]/).map((r) => r.trim()).filter(Boolean),
    webhook: { enabled: f.webhook_enabled.checked, kind: f.webhook_kind.value, url: f.webhook_url.value },
    events: { down: f.down.checked, start: f.start.checked, deploy: f.deploy.checked, disk: f.disk.checked },
    disk_percent: Number(f.disk_percent.value) || 0,
  };
}

alertsForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = alertsForm.querySelector('.form-error');
  error.textContent = '';
  try {
    await api('/alerts', 'PUT', alertsBody());
    toast('Alertas guardadas.');
    loadAlerts();
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
    // Lo envió el interruptor y no se guardó: vuelve a como estaba.
    if (!e.submitter) $('#alerts-enabled').checked = !$('#alerts-enabled').checked;
    syncAlerts();
  }
});
$('#alerts-enabled').onchange = () => alertsForm.requestSubmit();

// Cada canal se prueba con lo que hay en el formulario, sin guardarlo. El error queda en su fila.
for (const b of alertsForm.querySelectorAll('.alerts-test')) {
  b.onclick = async () => {
    const card = b.closest('.channel');
    let error = card.querySelector('.channel-error');
    if (!error) {
      error = el('p', { className: 'form-error channel-error', role: 'alert' });
      b.closest('.buttons').before(error);
    }
    error.textContent = '';
    const label = b.textContent;
    b.disabled = true;
    b.textContent = 'Enviando…';
    try {
      const r = await api(`/alerts/test?channel=${b.dataset.channel}`, 'POST', alertsBody());
      toast(`Prueba enviada: ${r.to}.`);
    } catch (err) {
      if (!err.cancelled) error.textContent = err.message;
    } finally {
      b.disabled = false;
      b.textContent = label;
    }
  };
}

$('#settings').onclick = () => openConfig();
$('#config-close').onclick = closeConfig;
$('#home-link').onclick = openHome;
$('#resources-link').onclick = openResources;
$('#home-add').onclick = () => $('#add').click();
$('#home-audit').onclick = () => openConfig('audit');
document.querySelectorAll('[data-section]').forEach((b) => (b.onclick = () => showSection(b.dataset.section)));

// ---------- Lista y detalle ----------

async function refresh() {
  clearTimeout(timer);
  try {
    instances = await api('/instances');
    $('#panel').hidden = false;
    $('#login').hidden = true;
    render();
  } catch (e) {
    if (!$('#login').hidden) return;
    toast(e.message);
  }
  clearTimeout(timer);
  timer = setTimeout(refresh, instances.some((i) => i.op?.running) ? 800 : 3000);
}

const selected = () => instances.find((i) => i.id === current);

function stateText(i) {
  if (i.op?.running) return i.op.kind;
  return i.running ? 'Encendido' : 'Detenido';
}

function render() {
  if (!selected()) select(instances[0]?.id ?? null, false);
  const onDetail = view === 'instances';
  $('#list').replaceChildren(...instances.map((i) => {
    const ports = (i.server?.connectors || []).map((c) => c.port).join(', ');
    const button = el('button', { className: 'item' },
      el('span', { className: `dot ${i.op?.running ? 'busy' : i.running ? 'on' : ''}` }),
      el('span', { className: 'item-text' },
        el('strong', { textContent: i.config.name }),
        el('small', { textContent: [stateText(i), ports].filter(Boolean).join(' · ') })));
    if (i.id === current && onDetail) button.setAttribute('aria-current', 'true');
    button.onclick = () => openInstance(i.id);
    return button;
  }));
  $('#empty').hidden = instances.length > 0 || view === 'config';
  if (!instances.length && me && !can('admin')) {
    $('#empty-title').textContent = 'No tienes instancias asignadas';
    $('#empty-text').textContent = 'Pide a un admin que te dé acceso a las instancias que necesitas.';
  }
  $('#detail').hidden = instances.length === 0 || !onDetail;
  $('#home').hidden = instances.length === 0 || view !== 'home';
  $('#resources').hidden = instances.length === 0 || view !== 'resources';
  if (view === 'home' && instances.length) renderHome();
  const i = selected();
  if (i && onDetail) renderDetail(i);
}

function renderDetail(i) {
  const busy = !!i.op?.running;
  $('#name').textContent = i.config.name;
  const http = i.server?.connectors.map((c) => `${c.kind.toUpperCase()} ${c.port}`).join(', ');
  const state = $('#state');
  state.textContent = stateText(i);
  state.className = `badge ${busy ? 'busy' : i.running ? 'on' : 'off'}`;
  $('#facts').textContent = [
    i.version && `Tomcat ${i.version}`,
    http,
    i.proc && `${size(i.proc.memory)} de memoria`,
    i.proc && `encendido hace ${uptime(i.proc.uptime)}`,
    i.proc && `PID ${i.proc.pid}`,
    i.config.service && `servicio ${i.config.service}`,
  ].filter(Boolean).join(' · ');
  $('#warnings').replaceChildren(...i.warnings.map((w) => el('p', { className: 'notice warn', textContent: w })));

  const buttons = { start: !i.running, restart: i.running, stop: i.running };
  for (const [what, show] of Object.entries(buttons)) {
    const b = $(`[data-do=${what}]`);
    b.hidden = !show;
    b.disabled = busy;
  }
  // Con Tomcat detenido no se despliega: el panel no podría comprobar que la app responda.
  const locked = busy || uploading || !i.running;
  const why = !i.running ? 'Inicia Tomcat para desplegar o restaurar.' : '';
  $('#new-war').disabled = locked;
  $('#new-war').title = why;
  $('#apps-hint').textContent = why || sessionsHint;
  document.querySelectorAll('#apps button, #apps select').forEach((b) => { b.disabled = locked; b.title = why; });

  if (!uploading) renderOp(i);
  // También si cambió la versión de Tomcat: el formulario General guardaría la carpeta vieja.
  if (tabNow() === 'settings' && settingsData && !busy && (settingsData.home !== i.config.home
      || (settingsData.running !== i.running && !$('#settings-panel').contains(document.activeElement)))) loadSettings();
  const key = [i.id, busy, i.op?.kind, i.op?.outcome, i.op?.message].join('|');
  if (key !== appsKey && !busy) {
    appsKey = key;
    loadApps(i.id);
    loadLogFiles(i.id);
  } else if (!busy && i.running && Date.now() - appsAt > 15000 && !$('#apps').contains(document.activeElement)) {
    loadApps(i.id); // para que el número de sesiones no quede viejo
  }
}

const opStart = {};
function elapsedText(id) {
  const s = Math.max(0, Math.round((Date.now() - (opStart[id] ?? Date.now())) / 1000));
  return s < 60 ? `${s} s` : `${Math.floor(s / 60)} min ${s % 60} s`;
}
setInterval(() => { const e = $('#op-elapsed'); if (e && current) e.textContent = elapsedText(current); }, 1000);

// Un aviso de algo que salió bien se cierra solo; los de error o advertencia esperan a la persona.
const OK_LINGER = 8;
let opTimer = null;

function renderOp(i) {
  const box = $('#op'), op = i.op;
  const key = op ? JSON.stringify([i.id, { ...op, age: undefined }]) : '';
  if (op?.running) delete dismissed[i.id];
  // Uno que terminó bien hace rato ya no se muestra al abrir la instancia.
  const stale = op && !op.running && op.outcome === 'ok' && op.age >= OK_LINGER && box.dataset.key !== key;
  if (!op || dismissed[i.id] === key || stale) { clearTimeout(opTimer); box.hidden = true; box.dataset.key = ''; return; }
  if (box.dataset.key === key) return;
  box.dataset.key = key;
  clearTimeout(opTimer);
  box.hidden = false;
  box.className = `op ${op.running ? 'busy' : op.outcome}`;
  const last = op.steps.length - 1;
  const parts = [];
  if (op.running) {
    // Desde cuándo corre, para que se vea que avanza aunque un paso tarde.
    opStart[i.id] ??= Date.now();
    parts.push(el('div', { className: 'op-head' }, el('span', { className: 'spinner', role: 'status', ariaLabel: 'Trabajando' }),
      el('strong', { textContent: op.kind }), el('span', { className: 'elapsed', id: 'op-elapsed', textContent: elapsedText(i.id) })));
    parts.push(el('ol', {}, ...op.steps.map((s, n) => n === last
      ? el('li', { className: 'now' }, s, el('span', { className: 'spinner', ariaHidden: 'true' }))
      : el('li', { textContent: s, className: 'done' }))));
  } else {
    delete opStart[i.id];
    parts.push(el('strong', { textContent: op.kind }));
    const errs = op.config_errors ?? [];
    if (errs.length) {
      parts.push(el('p', { textContent: 'La configuración tiene errores y Tomcat no arrancaría, así que no se detuvo: sigue como estaba. Esto dijo Tomcat:' }));
      parts.push(configLines(errs));
    } else parts.push(el('p', { textContent: op.message }));
    const row = el('div', { className: 'op-buttons' });
    if (errs.length) {
      const spot = errorSpot(errs);
      row.append(need('operator', el('button', { textContent: `Ver ${spotName(spot)}`, onclick: () => openConfFile(spot.path, spot.line) })));
      row.append(need('operator', el('button', { className: 'warning', textContent: 'Reiniciar sin comprobar', onclick: () => act('restart-unchecked') })));
    }
    if (op.rollback && op.outcome !== 'ok') {
      const [app, stamp] = op.rollback;
      row.append(need('operator', el('button', { textContent: 'Volver a la versión anterior', onclick: () => restore(app, stamp) })));
    }
    if (op.outcome === 'error' && i.running && !i.config.service && op.message.includes('forzar')) {
      row.append(need('operator', el('button', { className: 'danger', textContent: 'Forzar cierre', onclick: () => act('kill') })));
    }
    const close = () => {
      clearTimeout(opTimer);
      dismissed[i.id] = key;
      if (selected()?.id === i.id) renderOp(selected());
    };
    row.append(el('button', { className: 'link', textContent: 'Cerrar aviso', onclick: close }));
    parts.push(row);
    if (op.outcome === 'ok') {
      const left = Math.max(1, OK_LINGER - (op.age ?? 0));
      const bar = el('span', { className: 'op-timer', ariaHidden: 'true' });
      bar.style.animationDuration = `${left}s`;
      parts.push(bar);
      // Con el mouse o el foco encima, espera; al salir, le da unos segundos más.
      const arm = (secs) => { clearTimeout(opTimer); opTimer = setTimeout(close, secs * 1000); };
      box.onmouseenter = box.onfocusin = () => { clearTimeout(opTimer); box.classList.add('paused'); };
      box.onmouseleave = box.onfocusout = (e) => {
        if (box.contains(e.relatedTarget)) return;
        box.classList.remove('paused');
        bar.style.animation = 'none'; void bar.offsetWidth; bar.style.animation = ''; bar.style.animationDuration = '4s';
        arm(4);
      };
      arm(left);
    } else {
      box.onmouseenter = box.onfocusin = box.onmouseleave = box.onfocusout = null;
    }
  }
  box.classList.remove('paused');
  box.replaceChildren(...parts);
}

function select(id, draw = true) {
  // Elegir una instancia a propósito (no al refrescar) sale de Configuración.
  if (draw && view !== 'instances') { view = 'instances'; setView('instances'); }
  if (id === current) return;
  current = id;
  appsKey = '';
  closeLog();
  $('#apps').replaceChildren();
  $('#log-type').replaceChildren();
  $('#log-date').replaceChildren();
  $('#log-filter').value = '';
  resetConf();
  usersFor = null;
  $('#users-rows').replaceChildren();
  settingsFor = null;
  $('#settings-note').hidden = true;
  if (draw) render();
  if (tabNow() === 'conf' && current) loadConfFiles();
  if (tabNow() === 'users' && current) loadUsers();
  if (tabNow() === 'settings' && current) loadSettings();
  metricsData = null;
  if (tabNow() === 'metrics' && current) loadMetrics();
}

const act = attempt(async (what) => {
  const i = selected(), name = i.config.name;
  const texts = {
    stop: [`¿Detener ${name}?`, ['Todas sus aplicaciones dejarán de responder hasta que lo inicies otra vez.'], 'Detener', 'danger solid'],
    restart: [`¿Reiniciar ${name}?`, ['Sus aplicaciones no responderán mientras reinicia, y las sesiones abiertas pueden perderse.'], 'Reiniciar', 'warning solid'],
    'restart-unchecked': [`¿Reiniciar ${name} sin comprobar?`, [
      'Tomcat dijo que su configuración tiene errores. Si los tiene de verdad, se detendrá y no volverá a arrancar hasta que los corrijas.',
      'Hazlo solo si sabes que el aviso no aplica.'], 'Reiniciar de todos modos', 'danger solid'],
    kill: [`¿Forzar el cierre de ${name}?`, ['El proceso se corta de inmediato. Lo que las aplicaciones estén guardando en este momento puede quedar a medias.'], 'Forzar cierre', 'danger solid'],
  };
  if (texts[what] && !(await ask(...texts[what]))) return;
  const path = what === 'restart-unchecked' ? 'restart?unchecked=true' : what;
  await api(`/instances/${i.id}/action/${path}`, 'POST');
  await refresh();
  if (tabNow() === 'metrics') loadMetrics();
});

// Lo que respondió catalina configtest, una línea por error.
const configLines = (lines) => el('pre', { className: 'config-lines', textContent: lines.join('\n') });

// El archivo y la línea del error: setenv ("bin/setenv.sh: line 2") o server.xml ("lineNumber: 124").
function errorSpot(lines) {
  for (const l of lines) {
    const m = l.match(/(bin[\\/]setenv\.(?:sh|bat))(?::? line (\d+))?/);
    if (m) return { path: m[1].replace('\\', '/'), line: Number(m[2] ?? 0) };
  }
  for (const l of lines) { const m = l.match(/lineNumber: (\d+)|line \[(\d+)\]/); if (m) return { path: 'conf/server.xml', line: Number(m[1] ?? m[2]) }; }
  return { path: 'conf/server.xml', line: 0 };
}
const spotName = (spot) => spot.path.split('/').pop();

// Abre un archivo en la pestaña Archivos y, si se indica, lleva el cursor a esa línea.
async function openConfFile(path, line = 0) {
  showTab('conf');
  if (conf?.file.path !== path) await openConf(path);
  if (conf?.file.path !== path || !line) return;
  const lines = text.value.split('\n');
  const n = Math.min(line, lines.length);
  const start = lines.slice(0, n - 1).reduce((sum, l) => sum + l.length + 1, 0);
  text.focus();
  text.setSelectionRange(start, start + lines[n - 1].length);
  const height = parseFloat(getComputedStyle(text).lineHeight) || 20;
  text.scrollTop = Math.max(0, (n - 1) * height - text.clientHeight / 3);
}

$('#conf-check').onclick = attempt(async () => {
  const b = $('#conf-check'), id = current, label = b.textContent;
  b.disabled = true;
  b.textContent = 'Comprobando…';
  try {
    const r = await api(`/instances/${id}/configtest`, 'POST');
    if (id !== current) return;
    if (r.result === 'ok') toast('La configuración está bien: Tomcat la puede leer.');
    else if (r.result === 'skipped') toast(`No se pudo comprobar: ${r.note}.`);
    else {
      const spot = errorSpot(r.lines);
      if (await ask('La configuración tiene errores', ['Tomcat no arrancaría así. Esto dijo:', configLines(r.lines)], `Ver ${spotName(spot)}`))
        openConfFile(spot.path, spot.line);
    }
  } finally {
    b.disabled = false;
    b.textContent = label;
  }
});
document.querySelectorAll('[data-do]').forEach((b) => (b.onclick = () => act(b.dataset.do)));

// Abre el detalle de una instancia desde la lista o desde Inicio.
async function openInstance(id) {
  if (view === 'instances') { if (id !== current && await leaveConf()) select(id); return; }
  if (id !== current) select(id, false);
  setView('instances');
}

// ---------- Inicio: todas las instancias de un vistazo ----------

let homeAuditAt = 0;
function renderHome() {
  const on = instances.filter((i) => i.running).length, busy = instances.filter((i) => i.op?.running).length;
  const warns = instances.reduce((n, i) => n + i.warnings.length, 0);
  $('#home-summary').textContent = [
    `${instances.length} ${instances.length === 1 ? 'instancia' : 'instancias'}`,
    `${on} ${on === 1 ? 'encendida' : 'encendidas'}`,
    `${instances.length - on} ${instances.length - on === 1 ? 'detenida' : 'detenidas'}`,
    busy && `${busy} con una operación en curso`,
    warns && `${warns} ${warns === 1 ? 'aviso' : 'avisos'}`,
  ].filter(Boolean).join(' · ');
  // No se redibuja si nada cambió, así no se pierde el foco de un botón.
  const key = JSON.stringify(instances.map((i) => [i.id, i.config.name, i.running, i.op?.running, i.op?.kind, i.version, i.warnings,
    i.server?.connectors, i.proc && Math.round(i.proc.memory / 1048576), i.proc && Math.floor(i.proc.uptime / 60), me?.role]));
  if ($('#home-cards').dataset.key !== key) {
    $('#home-cards').dataset.key = key;
    $('#home-cards').replaceChildren(...instances.map(homeCard));
  }
  if (Date.now() - homeAuditAt > 15000) { homeAuditAt = Date.now(); loadHomeActivity(); }
}

function homeCard(i) {
  const busy = !!i.op?.running;
  const ports = (i.server?.connectors || []).map((c) => `${c.kind.toUpperCase()} ${c.port}`).join(' · ');
  const state = el('span', { className: `badge ${busy ? 'busy' : i.running ? 'on' : 'off'}`, textContent: stateText(i) });
  const facts = el('dl', { className: 'inst-facts' });
  const fact = (k, v) => v && facts.append(el('dt', { textContent: k }), el('dd', { textContent: v }));
  fact('Versión', i.version ? `Tomcat ${i.version}` : 'Sin identificar');
  fact('Puertos', ports || '—');
  fact('Memoria', i.proc ? size(i.proc.memory) : '—');
  fact('Encendido', i.proc ? `hace ${uptime(i.proc.uptime)}` : '—');
  const actions = el('div', { className: 'inst-actions' }, el('button', { textContent: 'Abrir', onclick: () => openInstance(i.id) }));
  const card = el('article', { className: `inst-card${i.warnings.length ? ' has-warn' : ''}` },
    el('header', {},
      el('h3', {}, el('button', { className: 'inst-name', textContent: i.config.name, onclick: () => openInstance(i.id) })), state),
    facts);
  if (busy) card.append(el('p', { className: 'inst-op' }, el('span', { className: 'spinner', ariaHidden: 'true' }), i.op.steps.at(-1) ?? i.op.kind));
  if (i.warnings.length) card.append(el('p', { className: 'inst-warn', textContent: i.warnings.length === 1 ? i.warnings[0] : `${i.warnings.length} avisos: ${i.warnings[0]}` }));
  card.append(actions);
  return card;
}

const loadHomeActivity = attempt(async () => {
  const rows = (await api('/audit?limit=8')).rows;
  $('#home-activity-title').textContent = me?.role === 'admin' ? 'Actividad reciente' : 'Tu actividad reciente';
  $('#home-audit').textContent = me?.role === 'admin' ? 'Ver todo el historial' : 'Ver tu historial';
  const names = { ok: 'Correcto', warn: 'Con aviso', error: 'Error' };
  $('#home-activity').replaceChildren(...(rows.length ? rows.map((r) => el('tr', {},
    el('td', { textContent: r.time }), el('td', { textContent: r.user ?? '' }), el('td', { textContent: r.instance }), el('td', { textContent: r.action }),
    el('td', { className: r.result, textContent: names[r.result] ?? r.result })))
    : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: 'Todavía no hay actividad.' }))]));
});

// ---------- Aplicaciones ----------

// "tienda##002" -> "/tienda", "ROOT" -> "/": así nombra Tomcat el contexto.
const contextOf = (url) => url === '/' ? '/' : url.replace(/\/$/, '');

let sessionsHint = '', appsAt = 0;
const loadApps = attempt(async (id) => {
  appsAt = Date.now();
  const list = await api(`/instances/${id}/apps`);
  if (id !== current) return;
  const i = selected();
  const counts = i.running ? await api(`/instances/${id}/sessions`).catch(() => null) : null;
  if (id !== current) return;
  sessionsHint = i.running && counts && !counts.configured ? 'Para ver las sesiones, configura el acceso al Manager en Ajustes.'
    : counts?.error ? `Sesiones: ${counts.error}` : '';
  if (i.running) $('#apps-hint').textContent = sessionsHint;
  const http = i.server?.connectors.find((c) => c.kind === 'http');
  // Las apps quitadas no van en la lista principal: tienen su propio diálogo.
  appsList = list;
  removedApps = list.filter((a) => a.removed);
  $('#removed-apps').hidden = !removedApps.length;
  $('#removed-apps').textContent = `Quitadas (${removedApps.length})`;
  if ($('#removed-dialog').open) renderRemoved();
  const rows = list.filter((a) => !a.removed).map((a) => {
    const n = counts?.counts?.[contextOf(a.url)];
    const stopped = a.state === 'stopped';
    const name = i.running && http && !stopped
      ? el('a', { textContent: a.name, href: `http://${location.hostname}:${http.port}${a.url}`, target: '_blank', rel: 'noopener' })
      : el('span', { textContent: a.name });
    const nameCell = el('td', {}, name);
    if (stopped) nameCell.append(el('span', { className: 'app-tag', textContent: 'Detenida' }));
    if (a.state === 'missing') nameCell.append(el('span', { className: 'app-tag bad', textContent: 'No cargó', title: 'Tomcat no la tiene cargada. Revisa la consola.' }));
    const v = a.current;
    if (v) nameCell.append(el('small', { className: 'version', textContent: v.version ? `v${v.version}` : v.file }));
    const actions = el('td', { className: 'row-actions' });
    const locked = !i.running || !!i.op?.running;
    const lockedTitle = i.running ? '' : 'Inicia Tomcat para reiniciar o desplegar.';
    if (a.protected) {
      actions.append(el('span', { className: 'muted', textContent: 'La usa el panel' }));
    } else {
      actions.append(
        need('operator', el('button', { textContent: 'Reiniciar', title: locked ? lockedTitle : 'Recarga solo esta app, sin reiniciar Tomcat.', disabled: locked || stopped, onclick: () => reloadApp(a.name) })),
        need('operator', el('button', { textContent: 'Actualizar', title: locked ? lockedTitle : 'Sube un WAR nuevo de esta app.', disabled: locked, onclick: () => pickWar(a.name) })),
        need('operator', el('button', { textContent: 'Archivos', title: 'Sube archivos sueltos a la carpeta de la app, como parche.', disabled: !!i.op?.running, onclick: () => openPatch(a.name) })),
        appMenu(a, n, i, locked));
    }
    
    const sessionsCell = el('td', { className: 'num' });
    if (n > 0) sessionsCell.append(el('button', { className: 'link', textContent: String(n), title: `Ver ${n === 1 ? 'la sesión' : `las ${n} sesiones`}`, onclick: () => openSessions(a.name) }));
    else sessionsCell.textContent = n === 0 ? '0' : '—';
    return el('tr', {}, nameCell, sessionsCell, el('td', { textContent: size(a.size) }),
      el('td', { textContent: date(a.modified) }), actions);
  });
  $('#apps').replaceChildren(...(rows.length ? rows
    : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: 'Aún no hay aplicaciones. Sube un WAR para empezar.' }))]));
});

// Botón con menú desplegable. fill(item) devuelve las opciones.
function dropMenu(text, label, fill) {
  const list = el('div', { className: 'menu-list', hidden: true, role: 'menu' });
  const item = (t, onclick, extra = {}) => el('button', { type: 'button', role: 'menuitem', textContent: t, onclick: () => { list.hidden = true; onclick(); }, ...extra });
  list.append(...fill(item));
  const toggle = el('button', { type: 'button', textContent: text, ariaHasPopup: 'menu', ariaLabel: label });
  toggle.onclick = (e) => {
    e.stopPropagation();
    const open = list.hidden;
    document.querySelectorAll('.menu-list').forEach((m) => { m.hidden = true; });
    if (!open) return;
    // Fijo respecto a la ventana: la tabla recorta lo que sobresale.
    const r = toggle.getBoundingClientRect();
    list.style.right = `${window.innerWidth - r.right}px`;
    list.hidden = false;
    const below = r.bottom + 4 + list.offsetHeight <= window.innerHeight;
    list.style.top = below ? `${r.bottom + 4}px` : `${r.top - 4 - list.offsetHeight}px`;
  };
  return el('div', { className: 'menu' }, toggle, list);
}

// Menú "Más" de cada app: lo que se usa menos.
function appMenu(a, sessions, i, locked) {
  return dropMenu('Más ▾', `Más acciones de ${a.name}`, (item) => {
    const list = [];
    const managed = i.running && i.config.manager_user;
    if (a.state === 'stopped') list.push(need('operator', item('Iniciar', () => powerApp(a.name, 'start', sessions), { disabled: locked || !managed })));
    else list.push(need('operator', item('Detener', () => powerApp(a.name, 'stop', sessions), { disabled: locked || !managed || a.state === 'missing',
      title: managed ? '' : 'Necesita Tomcat encendido y el acceso al Manager.' })));
    list.push(item('Historial y versiones', () => openHistory(a.name)));
    if (instances.length > 1 && !a.removed) list.push(need('operator', item('Desplegar en varias instancias…', () => openBatch(a.name))));
    // Quitar no necesita Tomcat encendido.
    list.push(need('operator', item('Quitar…', () => removeApp(a.name, sessions), { className: 'danger', disabled: !!i.op?.running })));
    return list;
  });
}
document.addEventListener('click', (e) => {
  if (!e.target.closest('.menu')) document.querySelectorAll('.menu-list').forEach((m) => { m.hidden = true; });
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') document.querySelectorAll('.menu-list').forEach((m) => { m.hidden = true; });
});
window.addEventListener('scroll', () => document.querySelectorAll('.menu-list').forEach((m) => { m.hidden = true; }), true);

const powerApp = attempt(async (app, command, sessions) => {
  const i = selected();
  if (command === 'stop') {
    const lines = ['La app deja de responder hasta que la inicies. Tomcat y las demás apps siguen funcionando.',
      'Si Tomcat se reinicia, la app vuelve a iniciar sola.'];
    if (sessions > 0) lines.push(el('p', { className: 'notice warn', textContent: `Tiene ${sessions} ${sessions === 1 ? 'sesión activa' : 'sesiones activas'}.` }));
    if (!(await ask(`¿Detener ${app}?`, lines, 'Detener', 'danger solid'))) return;
  }
  const r = await api(`/instances/${i.id}/apps/power/${command}?app=${encodeURIComponent(app)}`, 'POST');
  toast(r.message);
  loadApps(i.id);
});

const versionText = (w) => w ? (w.version ? `v${w.version}` : (w.sha ? `sin versión · ${w.sha}` : '—')) : '—';

let historyApp = null;
const openHistory = attempt(async (app) => {
  historyApp = app;
  const i = selected();
  const a = appsList.find((x) => x.name === app);
  const rows = await api(`/instances/${i.id}/apps/history?app=${encodeURIComponent(app)}`);
  $('#history-title').textContent = `Historial de ${app}`;
  $('#history-current').textContent = a?.current
    ? `Instalada: ${versionText(a.current)}, archivo ${a.current.file}.`
    : 'El panel todavía no tiene registrada la versión instalada: se anota desde el próximo despliegue.';
  const locked = !i.running || !!i.op?.running;
  const keep = i.config.keep_backups ?? 5;
  const total = (a?.backups ?? []).reduce((n, b) => n + (a.sizes?.[b] ?? 0), 0);
  $('#history-keep').textContent = `Se guardan las últimas ${keep}${a?.backups.length ? `; estas ocupan ${size(total)}` : ''}. Volver a una reemplaza la actual, que también se guarda. Cuántas se guardan se cambia en Ajustes.`;
  const now = $('#history-backup');
  now.disabled = !a || a.removed || !!i.op?.running;
  now.title = a?.removed ? 'La app está quitada: no hay versión instalada que respaldar.' : 'Guarda una copia de la versión instalada sin desplegar nada.';
  $('#history-versions').replaceChildren(...(a?.backups.length ? a.backups.map((b) => {
    const w = a.versions?.[b];
    const back = need('operator', el('button', { textContent: 'Restaurar', disabled: locked, title: i.running ? 'Vuelve a esta versión; la actual también se guarda.' : 'Inicia Tomcat para restaurar.' }));
    back.onclick = () => { $('#history-dialog').close(); restore(app, b, a.restart); };
    const get = need('operator', el('a', { className: 'button', textContent: 'Descargar', download: '',
      href: `/api/instances/${i.id}/apps/backups/download?app=${encodeURIComponent(app)}&stamp=${encodeURIComponent(b)}` }));
    const drop = need('admin', el('button', { className: 'danger', textContent: 'Borrar', disabled: !!i.op?.running }));
    drop.onclick = attempt(async () => {
      const last = a.removed && a.backups.length === 1;
      const lines = [`Se borra el respaldo del ${stampDate(b)} (${versionText(w)}, ${size(a.sizes?.[b] ?? 0)}). No se podrá volver a esa versión.`];
      if (last) lines.push(el('p', { className: 'notice warn', textContent: 'Es el último respaldo de una app quitada: la app desaparece de Quitadas.' }));
      if (!(await ask('¿Borrar este respaldo?', lines, 'Borrar', 'danger solid'))) return;
      await api(`/instances/${i.id}/apps/backups?app=${encodeURIComponent(app)}&stamp=${encodeURIComponent(b)}`, 'DELETE');
      toast('Respaldo borrado.');
      await loadApps(i.id);
      if (last) $('#history-dialog').close(); else openHistory(app);
    });
    return el('tr', {}, el('td', {}, el('span', { textContent: versionText(w) }), w?.file ? el('small', { textContent: w.file }) : null),
      el('td', { textContent: stampDate(b) }), el('td', { className: 'num', textContent: size(a.sizes?.[b] ?? 0) }),
      el('td', { className: 'row-actions' }, back, get, drop));
  }) : [el('tr', {}, el('td', { colSpan: 4, className: 'muted', textContent: 'Todavía no hay versiones guardadas: se guarda una cada vez que despliegas encima, o con «Respaldar ahora».' }))]));
  const names = { ok: 'Bien', warn: 'Con aviso', error: 'Falló' };
  $('#history-rows').replaceChildren(...(rows.length ? rows.map((r) => el('tr', {},
    el('td', {}, stampDate(r.id), r.user ? el('small', { textContent: r.user }) : null),
    el('td', { textContent: r.action }),
    el('td', {}, el('span', { textContent: versionText(r) }), r.file ? el('small', { textContent: r.file }) : null),
    el('td', { textContent: r.mode }),
    el('td', { className: r.result, title: r.detail }, names[r.result] ?? r.result, r.result !== 'ok' ? el('small', { textContent: r.detail }) : null)))
    : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: 'Sin despliegues registrados todavía.' }))]));
  if (!$('#history-dialog').open) $('#history-dialog').showModal();
});

$('#history-backup').onclick = attempt(async () => {
  const i = selected(), app = historyApp;
  const b = $('#history-backup');
  b.disabled = true;
  try {
    await api(`/instances/${i.id}/apps/backups/now?app=${encodeURIComponent(app)}`, 'POST');
    toast(`Respaldo de ${app} guardado.`);
    await loadApps(i.id);
    openHistory(app);
  } finally { b.disabled = false; }
});

// ---------- Desplegar en varias instancias ----------

const batchForm = $('#batch-form'), batchPick = $('#batch-pick');
let batchToken = null, batchTargets = [], batchTimer = 0, batchId = null;
const BATCH_STATUS = { pending: 'En espera', running: 'Desplegando…', ok: 'Bien', warn: 'Con aviso', error: 'Falló', skipped: 'Sin desplegar' };

function batchStep(which) {
  batchForm.hidden = which !== 'form';
  batchPick.hidden = which !== 'pick';
  $('#batch-progress').hidden = which !== 'progress';
}

function openBatch(app = '') {
  clearTimeout(batchTimer);
  batchForm.reset();
  batchForm.elements.app.value = app;
  batchForm.dataset.fixed = app ? '1' : '';
  batchForm.querySelector('.form-error').textContent = '';
  batchStep('form');
  $('#batch-dialog').showModal();
}
$('#home-batch').onclick = () => openBatch();
batchForm.elements.file.onchange = () => {
  const f = batchForm.elements.file.files[0];
  if (f && !batchForm.dataset.fixed) batchForm.elements.app.value = f.name.replace(/\.war$/i, '');
};

batchForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = batchForm.querySelector('.form-error');
  error.textContent = '';
  const file = batchForm.elements.file.files[0], app = batchForm.elements.app.value.trim();
  const button = batchForm.querySelector('.primary');
  button.disabled = true;
  button.textContent = 'Subiendo…';
  try {
    const xhr = new XMLHttpRequest();
    const data = await new Promise((ok, fail) => {
      xhr.open('PUT', `/api/batch/upload?app=${encodeURIComponent(app)}&file=${encodeURIComponent(file.name)}`);
      xhr.setRequestHeader('x-panel', '1');
      xhr.upload.onprogress = (ev) => { button.textContent = ev.loaded === ev.total ? 'Revisando…' : `Subiendo ${Math.round((ev.loaded / ev.total) * 100)} %`; };
      xhr.onload = () => {
        let d = {};
        try { d = JSON.parse(xhr.responseText); } catch { /* sin detalle */ }
        if (xhr.status === 401) showLogin();
        xhr.status === 200 ? ok(d) : fail(new Error(d.error || `Error ${xhr.status}`));
      };
      xhr.onerror = () => fail(new Error('La subida se interrumpió.'));
      xhr.send(file);
    });
    batchToken = data.token;
    batchTargets = data.instances;
    $('#batch-war').textContent = `${data.app}: ${versionText(data.war)}, ${data.war.file} (${size(data.war.size)}). Marca dónde desplegarlo y ordénalas: va de arriba abajo.`;
    // Por defecto, las encendidas que ya tienen la app.
    batchTargets.forEach((t) => { t.pick = t.installed && t.running; });
    renderBatchTargets();
    batchStep('pick');
  } catch (err) {
    error.textContent = err.message;
  } finally {
    button.disabled = false;
    button.textContent = 'Subir y revisar';
  }
});

function renderBatchTargets() {
  const n = batchTargets.filter((t) => t.pick).length;
  $('#batch-go').textContent = n ? `Desplegar en ${n} ${n === 1 ? 'instancia' : 'instancias'}` : 'Desplegar';
  $('#batch-go').disabled = n < 2;
  $('#batch-targets').replaceChildren(...batchTargets.map((t, i) => {
    const pick = el('input', { type: 'checkbox', checked: t.pick, disabled: !t.running, ariaLabel: `Desplegar en ${t.name}` });
    pick.onchange = () => { t.pick = pick.checked; renderBatchTargets(); };
    const move = (d) => { const j = i + d; [batchTargets[i], batchTargets[j]] = [batchTargets[j], batchTargets[i]]; renderBatchTargets(); };
    const up = el('button', { type: 'button', className: 'link', textContent: '↑', ariaLabel: `Subir ${t.name}`, disabled: i === 0, onclick: () => move(-1) });
    const down = el('button', { type: 'button', className: 'link', textContent: '↓', ariaLabel: `Bajar ${t.name}`, disabled: i === batchTargets.length - 1, onclick: () => move(1) });
    const now = !t.running ? 'Tomcat detenido: inícialo para desplegar aquí.' : t.installed ? (t.current ? `Instalada: ${versionText(t.current)}` : 'Instalada, con una versión que el panel no registró.') : 'No tiene la app: se crea.';
    return el('tr', { className: t.pick ? '' : 'muted' },
      el('td', {}, pick),
      el('td', {}, el('span', { textContent: t.name }), ...t.warnings.map((w) => el('small', { className: 'warn', textContent: w }))),
      el('td', { textContent: now }),
      el('td', { className: 'row-actions' }, up, down));
  }));
}

$('#batch-cancel').onclick = async () => {
  if (batchToken) await api(`/batch/${batchToken}`, 'DELETE').catch(() => {});
  batchToken = null;
  $('#batch-dialog').close();
};

batchPick.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = batchPick.querySelector('.form-error');
  error.textContent = '';
  const chosen = batchTargets.filter((t) => t.pick);
  const lines = [`Se despliega en este orden: ${chosen.map((t) => t.name).join(' → ')}.`,
    'Si una instancia tiene que reiniciar Tomcat, todas sus apps dejan de responder por un momento.'];
  if (!(await ask(`¿Desplegar en ${chosen.length} instancias?`, lines, 'Desplegar', 'warning solid'))) return;
  try {
    const r = await api(`/batch/${batchToken}`, 'POST', { instances: chosen.map((t) => t.id), stop_on_error: batchPick.elements.stop.checked, rollback: batchPick.elements.rollback.checked });
    batchToken = null;
    batchId = r.id;
    batchStep('progress');
    pollBatch();
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

const pollBatch = attempt(async () => {
  clearTimeout(batchTimer);
  const b = await api(`/batches/${batchId}`);
  $('#batch-items').replaceChildren(...b.items.map((it) => el('li', { className: `batch-item ${it.status}` },
    el('span', { className: 'batch-dot', ariaHidden: 'true' }),
    el('div', {}, el('strong', { textContent: it.name }), el('small', { textContent: BATCH_STATUS[it.status] ?? it.status }), it.message ? el('p', { textContent: it.message }) : null))));
  const done = b.items.filter((x) => ['ok', 'warn'].includes(x.status)).length;
  $('#batch-summary').textContent = b.running
    ? `Desplegando ${b.app} (${b.file}). Puedes cerrar esta ventana: sigue en segundo plano y queda en el historial.`
    : `Terminó: ${done} de ${b.items.length} bien.`;
  if (b.running) batchTimer = setTimeout(pollBatch, 1000);
  else { refresh(); if (selected()) loadApps(selected().id); }
});
$('#batch-dialog').addEventListener('close', () => {
  if (batchId && !$('#batch-progress').hidden) {
    clearTimeout(batchTimer);
    const running = $('#batch-summary').textContent.startsWith('Desplegando');
    if (running) toast('El despliegue sigue en segundo plano. El resultado queda en el historial.');
  }
  if (batchToken) { api(`/batch/${batchToken}`, 'DELETE').catch(() => {}); batchToken = null; }
});

// ---------- Tokens de despliegue ----------

const tokenForm = $('#token-form');
const instanceName = (id) => instances.find((i) => i.id === id)?.config.name ?? `(quitada: ${id})`;
// Ejemplo de curl para una instancia; la app es la que se reemplaza.
const curlFor = (id, token) => `curl --fail-with-body -X PUT \\\n  -H "Authorization: Bearer ${token}" \\\n  --data-binary @target/mi-app.war \\\n  "${location.origin}/api/deploy/${id}?app=mi-app"`;

const loadTokens = attempt(async () => {
  const rows = await api('/tokens');
  tokenForm.querySelector('.form-error').textContent = '';
  const box = $('#token-instances');
  const checked = new Set([...box.querySelectorAll('input:checked')].map((c) => c.value));
  box.replaceChildren(...instances.map((i) => el('label', { className: 'check' },
    el('input', { type: 'checkbox', name: 'instance', value: i.id, checked: checked.has(i.id), disabled: tokenForm.elements.all.checked }), ` ${i.config.name}`)));
  $('#token-rows').replaceChildren(...(rows.length ? rows.map((t) => {
    const revoke = el('button', { className: 'danger', textContent: 'Revocar' });
    revoke.onclick = attempt(async () => {
      if (!(await ask(`¿Revocar el token ${t.name}?`, ['Deja de funcionar al momento: el CI/CD que lo use ya no podrá desplegar. No se puede deshacer; si lo necesitas, crea otro.'], 'Revocar', 'danger solid'))) return;
      await api(`/tokens/${t.id}`, 'DELETE');
      toast(`Token ${t.name} revocado.`);
      loadTokens();
    });
    return el('tr', {},
      el('td', {}, el('span', { textContent: t.name }), el('small', { textContent: `tp_…${t.hint}` })),
      el('td', { textContent: t.all ? 'Todas' : t.instances.map(instanceName).join(', ') }),
      el('td', {}, el('span', { textContent: t.created }), el('small', { textContent: t.created_by })),
      el('td', { textContent: t.last_used ?? 'Nunca' }),
      el('td', { className: 'row-actions' }, revoke));
  }) : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: 'Todavía no hay tokens.' }))]));
});
tokenForm.elements.all.onchange = () => tokenForm.querySelectorAll('[name=instance]').forEach((c) => { c.disabled = tokenForm.elements.all.checked; });
tokenForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = tokenForm.querySelector('.form-error');
  error.textContent = '';
  const all = tokenForm.elements.all.checked;
  const ids = [...tokenForm.querySelectorAll('[name=instance]:checked')].map((c) => c.value);
  try {
    const r = await api('/tokens', 'POST', { name: tokenForm.elements.name.value, instances: ids, all });
    tokenForm.reset();
    loadTokens();
    const code = el('code', { textContent: r.token });
    const copy = el('button', { type: 'button', textContent: 'Copiar' });
    copy.onclick = async () => {
      try { await navigator.clipboard.writeText(r.token); copy.textContent = 'Copiado'; } catch { getSelection().selectAllChildren(code); copy.textContent = 'Selecciónalo y cópialo'; }
    };
    const targets = all ? instances.map((i) => i.id) : ids;
    const examples = targets.slice(0, 3).map((id) => el('div', {}, el('strong', { textContent: instanceName(id) }), el('pre', { className: 'curl', textContent: curlFor(id, 'TU_TOKEN') })));
    const no = $('#ask [value=no]');
    no.hidden = true;
    await ask(`Token ${r.record.name}`, [
      'Guárdalo como secreto en tu CI/CD (en Jenkins, una credencial «Secret text»; en GitHub, un secret del repositorio). No se volverá a mostrar.',
      el('div', { className: 'secret' }, code, copy),
      'Para desplegar, manda el WAR así. Cambia mi-app por el nombre de la app: si ya existe se actualiza, si no se crea. La respuesta llega cuando termina, y con --fail-with-body el paso del CI falla si el despliegue falla.',
      ...examples,
    ], 'Listo').finally(() => { no.hidden = false; });
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

// ---------- Exportar e importar la configuración ----------

const exportForm = $('#export-form'), importForm = $('#import-form');
exportForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = exportForm.querySelector('.form-error');
  error.textContent = '';
  const f = exportForm.elements;
  if (f.passphrase.value !== f.again.value) { error.textContent = 'Las dos frases no coinciden.'; return; }
  const send = async (retried) => {
    const res = await fetch('/api/panel/export', { method: 'POST', headers: { 'x-panel': '1', 'content-type': 'application/json' }, body: JSON.stringify({ passphrase: f.passphrase.value }) });
    if (res.status === 403 && !retried) {
      const data = await res.clone().json().catch(() => ({}));
      if (data.reauth) {
        if (!(await reauth())) return null;
        return send(true);
      }
    }
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || `Error ${res.status}`);
    return res;
  };
  try {
    const res = await send(false);
    if (!res) return;
    const name = /filename="([^"]+)"/.exec(res.headers.get('content-disposition') || '')?.[1] || 'tomcat-panel.json';
    const url = URL.createObjectURL(await res.blob());
    const a = el('a', { href: url, download: name });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 10_000);
    exportForm.reset();
    toast(`Se descargó ${name}. Guarda la frase en otro lado: sin ella no se puede importar.`);
  } catch (err) {
    error.textContent = err.message;
  }
});

function resetImport() {
  $('#import-preview').hidden = true;
  $('#import-apply').hidden = true;
  $('#import-check').hidden = false;
  importForm.querySelector('.form-error').textContent = '';
}
importForm.elements.file.onchange = resetImport;
importForm.elements.passphrase.oninput = resetImport;
const importBody = async (apply) => ({ text: await importForm.elements.file.files[0].text(), passphrase: importForm.elements.passphrase.value, apply });
importForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = importForm.querySelector('.form-error');
  error.textContent = '';
  try {
    const d = await api('/panel/import', 'POST', await importBody(false));
    const missing = d.instances.filter((x) => !x.exists);
    const box = $('#import-preview');
    box.replaceChildren(...[
      el('p', { textContent: `Exportado el ${d.created} en ${d.host || 'otro servidor'}${d.panel_version ? `, con la versión ${d.panel_version} del panel` : ''}.` }),
      el('div', { className: 'table-wrap' }, el('table', {},
        el('thead', {}, el('tr', {}, el('th', { textContent: 'Instancia' }), el('th', { textContent: 'Carpeta' }))),
        el('tbody', {}, ...(d.instances.length ? d.instances.map((x) => el('tr', {}, el('td', { textContent: x.name }),
          el('td', {}, el('code', { textContent: x.folder }), x.exists ? null : el('small', { className: 'error', textContent: 'No existe en este servidor' }))))
          : [el('tr', {}, el('td', { colSpan: 2, className: 'muted', textContent: 'Sin instancias.' }))])))),
      el('p', { textContent: `Usuarios: ${d.users.map((u) => `${u.username} (${u.role})`).join(', ')}.` }),
      el('p', { textContent: `Alertas: ${d.alerts ? 'activadas' : 'desactivadas'}.` }),
      missing.length ? el('p', { className: 'notice warn', textContent: `${missing.length === 1 ? 'Una carpeta no existe' : `${missing.length} carpetas no existen`} en este servidor. Cópialas a la misma ruta antes de encender esas instancias, o quítalas después de importar.` }) : null,
      el('p', { className: 'notice warn', textContent: 'Se reemplazan todas las instancias, usuarios y alertas de este panel. Se cierran las sesiones abiertas de los demás: entran de nuevo con la contraseña que tenían en el archivo.' })].filter(Boolean));
    box.hidden = false;
    $('#import-check').hidden = true;
    $('#import-apply').hidden = false;
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});
$('#import-apply').onclick = async () => {
  const error = importForm.querySelector('.form-error');
  error.textContent = '';
  if (!(await ask('¿Reemplazar la configuración de este panel?', ['Se reemplazan instancias, usuarios del panel y alertas por las del archivo. Conviene exportar la actual antes, por si necesitas volver.'], 'Importar y reemplazar', 'danger solid'))) return;
  try {
    await api('/panel/import', 'POST', await importBody(true));
    toast('Configuración importada.');
    setTimeout(() => location.reload(), 1200);
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
};

const reloadApp = attempt(async (app) => {
  const i = selected();
  const yes = await ask(`¿Reiniciar ${app}?`, [
    'Se detiene y se vuelve a cargar solo esta app. Las demás apps y Tomcat siguen funcionando.',
    'Mientras se carga no responde, y según cómo guarde sus sesiones, sus usuarios pueden tener que volver a entrar.',
  ], 'Reiniciar', 'warning solid');
  if (!yes) return;
  toast(`Reiniciando ${app}…`);
  await api(`/instances/${i.id}/apps/reload?app=${encodeURIComponent(app)}`, 'POST');
  toast(`${app} se reinició.`);
  loadApps(i.id);
});

// ---------- Parches: archivos sueltos en la carpeta de la app ----------

let patchApp = null, patchDir = '', patchChanged = false, patchCode = null;
// El editor se arma la primera vez: usa los colores y la búsqueda, definidos más abajo.
const patchEditor = () => (patchCode ??= codeEditor($('#patch-code')));
const openPatch = attempt(async (app) => {
  patchApp = app;
  patchDir = '';
  patchChanged = false;
  $('#patch-title').textContent = `Archivos de ${app}`;
  $('#patch-note').hidden = true;
  $('#patch-reload').hidden = true;
  $('#patch-search').value = '';
  closePatchEditor();
  await loadPatch();
  $('#patch-dialog').showModal();
  $('#patch-search').focus();
});

// Una fila de archivo o carpeta. `shown` es lo que se ve como nombre; `extra`, debajo (líneas encontradas).
function patchRow(path, e, shown, extra = []) {
  const name = e.dir ? el('button', { type: 'button', className: 'link', textContent: `${shown}/`, onclick: () => goPatch(path) })
    : el('span', { textContent: shown });
  const actions = el('td', { className: 'row-actions' });
  if (!e.dir) actions.append(
    el('button', { type: 'button', textContent: 'Editar', disabled: !editable(e), title: editable(e) ? '' : 'Solo archivos de texto de hasta 2 MB: los demás se reemplazan subiéndolos.', onclick: () => editPatchFile(path) }),
    ' ', el('button', { type: 'button', className: 'danger', textContent: 'Borrar', onclick: () => deletePatchFile(path) }));
  return el('tr', {}, el('td', {}, name, ...extra), el('td', { className: 'num', textContent: e.dir ? '' : size(e.size) }), el('td', { textContent: date(e.modified) }), actions);
}

async function loadPatch() {
  if ($('#patch-search').value.trim().length >= 2) return searchPatch();
  const i = selected();
  const d = await api(`/instances/${i.id}/apps/files?app=${encodeURIComponent(patchApp)}&path=${encodeURIComponent(patchDir)}`);
  $('#patch-root').textContent = `En el servidor: ${d.root}`;
  const parts = patchDir ? patchDir.split('/') : [];
  const crumb = (text, path) => el('button', { type: 'button', className: 'link', textContent: text, onclick: () => goPatch(path) });
  $('#patch-crumbs').replaceChildren(crumb(patchApp, ''), ...parts.flatMap((p, n) => [el('span', { className: 'muted', textContent: '/' }),
    n === parts.length - 1 ? el('strong', { textContent: p }) : crumb(p, parts.slice(0, n + 1).join('/'))]));
  $('#patch-crumbs').hidden = false;
  $('#patch-search-info').hidden = true;
  // Carpetas primero y orden natural: Modulo2 antes que Modulo10.
  const entries = d.entries.toSorted((x, y) => (y.dir - x.dir) || x.name.localeCompare(y.name, 'es', { numeric: true, sensitivity: 'base' }));
  const rows = entries.map((e) => patchRow(patchDir ? `${patchDir}/${e.name}` : e.name, e, e.name));
  if (parts.length) rows.unshift(el('tr', {}, el('td', { colSpan: 4 }, el('button', { type: 'button', className: 'link', textContent: '../', onclick: () => goPatch(parts.slice(0, -1).join('/')) }))));
  $('#patch-rows').replaceChildren(...(rows.length ? rows : [el('tr', {}, el('td', { colSpan: 4, className: 'muted', textContent: 'La carpeta está vacía.' }))]));
}
// Ir a una carpeta deja de lado la búsqueda.
const goPatch = attempt(async (path) => { patchDir = path; $('#patch-search').value = ''; await loadPatch(); });

// Marca lo buscado dentro de una línea encontrada.
function markTerm(line, term) {
  const out = [], low = line.toLowerCase(), t = term.toLowerCase();
  let last = 0;
  for (let at = low.indexOf(t); at >= 0 && t; at = low.indexOf(t, at + t.length)) {
    out.push(line.slice(last, at), el('mark', { textContent: line.slice(at, at + t.length) }));
    last = at + t.length;
  }
  out.push(line.slice(last));
  return out;
}

let patchSearchSeq = 0;
async function searchPatch() {
  const q = $('#patch-search').value.trim(), content = $('#patch-search-content').checked, seq = ++patchSearchSeq;
  const i = selected();
  const info = $('#patch-search-info');
  info.hidden = false;
  info.textContent = content ? 'Buscando en los nombres y dentro de los archivos…' : 'Buscando…';
  const d = await api(`/instances/${i.id}/apps/files/search?app=${encodeURIComponent(patchApp)}&q=${encodeURIComponent(q)}&content=${content}`);
  if (seq !== patchSearchSeq) return; // llegó la respuesta de una búsqueda anterior
  $('#patch-crumbs').hidden = true;
  info.textContent = `${d.hits.length} ${d.hits.length === 1 ? 'resultado' : 'resultados'} para «${q}» en toda la app${d.truncated ? ': se muestran los primeros, escribe algo más preciso para acotar' : ''}.`;
  const rows = d.hits.toSorted((x, y) => x.path.localeCompare(y.path, 'es', { numeric: true, sensitivity: 'base' })).map((h) => {
    const extra = h.lines.map(([n, line]) => el('button', { type: 'button', className: 'link patch-hit-lines', title: 'Abrir en esa línea',
      onclick: () => editPatchFile(h.path, q, n) }, `${n}: `, ...markTerm(line, q)));
    return patchRow(h.path, h, h.path, extra);
  });
  $('#patch-rows').replaceChildren(...(rows.length ? rows : [el('tr', {}, el('td', { colSpan: 4, className: 'muted', textContent: 'No se encontró nada.' }))]));
}
let patchSearchTimer = null;
$('#patch-search').addEventListener('input', () => {
  clearTimeout(patchSearchTimer);
  const q = $('#patch-search').value.trim();
  if (q.length === 1) return;
  patchSearchTimer = setTimeout(attempt(loadPatch), 300);
});
$('#patch-search').addEventListener('keydown', (e) => {
  // Esc limpia la búsqueda antes de cerrar el diálogo.
  if (e.key === 'Escape' && $('#patch-search').value) { e.preventDefault(); $('#patch-search').value = ''; attempt(loadPatch)(); }
});
$('#patch-search-content').onchange = attempt(loadPatch);

// Lo que seguro no es texto: se reemplaza subiéndolo, no en el editor.
const BINARY = /\.(class|jar|war|zip|gz|png|jpe?g|gif|ico|webp|pdf|woff2?|ttf|eot|otf|mp[34]|exe|dll|so|jasper)$/i;
const editable = (e) => e.size <= 2 * 1024 * 1024 && !BINARY.test(e.name);

// Marca de fecha para el respaldo: todo lo de una misma subida, edición o borrado va junto.
function patchStamp() {
  const p2 = (n) => String(n).padStart(2, '0'), t = new Date();
  return `${t.getFullYear()}${p2(t.getMonth() + 1)}${p2(t.getDate())}-${p2(t.getHours())}${p2(t.getMinutes())}${p2(t.getSeconds())}-${String(t.getMilliseconds()).padStart(3, '0')}`;
}

let patchEdit = null; // { path, original, version, crlf }
function closePatchEditor() {
  patchEdit = null;
  $('#patch-editor').hidden = true;
  $('#patch-history').hidden = true;
  $('#patch-browse').hidden = false;
}

// "20261227-180005-178" -> fecha legible.
function stampDate(stamp) {
  const m = stamp.match(/^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})/);
  return m ? date(new Date(+m[1], m[2] - 1, +m[3], +m[4], +m[5], +m[6]).getTime() / 1000) : stamp;
}

const openPatchHistory = attempt(async () => {
  const i = selected();
  const d = await api(`/instances/${i.id}/apps/files/backups?app=${encodeURIComponent(patchApp)}`);
  const list = d.backups.map((b) => {
    const rows = b.files.map((f) => el('tr', {},
      el('td', {}, el('span', { textContent: f.path }), ...(f.exists ? [] : [el('span', { className: 'app-tag', textContent: 'Ya no está en la app' })])),
      el('td', { className: 'num', textContent: size(f.size) }),
      el('td', { className: 'row-actions' }, el('button', { type: 'button', textContent: 'Restaurar', onclick: () => restorePatch(b.stamp, f.path) }))));
    const head = el('header', {}, el('strong', { textContent: stampDate(b.stamp) }));
    if (b.files.length > 1) head.append(el('button', { type: 'button', textContent: `Restaurar los ${b.files.length}`, onclick: () => restorePatch(b.stamp, '') }));
    return el('section', { className: 'patch-backup' }, head, el('table', {}, el('tbody', {}, ...rows)));
  });
  $('#patch-history-list').replaceChildren(...(list.length ? list : [el('p', { className: 'muted', textContent: 'Todavía no hay respaldos de archivos de esta app.' })]));
  $('#patch-browse').hidden = true;
  $('#patch-history').hidden = false;
});

const restorePatch = attempt(async (from, path) => {
  const what = path ? `${patchApp}/${path}` : `los archivos de ${stampDate(from)}`;
  if (!(await ask(`¿Restaurar ${what}?`, [
    `Vuelve ${path ? 'a la versión' : 'cada archivo a la versión'} del ${stampDate(from)}.`,
    'Lo que hay ahora en la app se guarda antes en un respaldo nuevo, así que también se puede deshacer.',
  ], 'Restaurar', 'warning solid'))) return;
  const i = selected();
  const r = await api(`/instances/${i.id}/apps/files/restore`, 'POST', { app: patchApp, from, path, stamp: patchStamp() });
  patchSaved(r.files.map((f) => `${f} (restaurado)`), []);
  await openPatchHistory();
});

$('#patch-history-btn').onclick = () => openPatchHistory();
$('#patch-history-back').onclick = attempt(async () => { closePatchEditor(); await loadPatch(); });
const patchDirty = () => patchEdit && patchEditor().value !== patchEdit.original;

// Abre un archivo en el editor. Con `term`, abre también la búsqueda con ese texto.
const editPatchFile = attempt(async (path, term, line) => {
  const i = selected();
  const d = await api(`/instances/${i.id}/apps/files/content?app=${encodeURIComponent(patchApp)}&path=${encodeURIComponent(path)}`);
  // El textarea trabaja con \n: si el archivo usa \r\n (Windows), se respeta al guardar.
  const crlf = d.text.includes('\r\n'), text = d.text.replace(/\r\n/g, '\n');
  patchEdit = { path, original: text, version: d.version, crlf };
  $('#patch-file').textContent = `${patchApp}/${path}`;
  $('#patch-browse').hidden = true;
  $('#patch-editor').hidden = false;
  $('#patch-note').hidden = true;
  const ed = patchEditor();
  ed.set(text, path);
  if (term) ed.openFind(term, line); else ed.focus();
});
$('#patch-find').onclick = () => patchEditor().openFind();

$('#patch-cancel').onclick = async () => {
  if (patchDirty() && !(await ask('¿Descartar los cambios?', [`Lo que escribiste en ${patchEdit.path} no se guardó.`], 'Descartar', 'danger solid'))) return;
  closePatchEditor();
};

$('#patch-save').onclick = attempt(async () => {
  const e = patchEdit, value = patchEditor().value;
  if (value === e.original) { toast('No hay cambios.'); return; }
  const ops = diffLines(e.original.split('\n'), value.split('\n'));
  const added = ops.filter(([t]) => t === 'add').length, removed = ops.filter(([t]) => t === 'del').length;
  if (!(await ask(`¿Guardar ${patchApp}/${e.path}?`, [
    `${added} ${added === 1 ? 'línea agregada' : 'líneas agregadas'}, ${removed} ${removed === 1 ? 'quitada' : 'quitadas'}. La versión actual se guarda en panel-backups/.patches de la instancia.`,
    el('div', { className: 'diff' }, ...renderDiff(ops)),
  ], 'Guardar'))) return;
  const i = selected(), body = e.crlf ? value.replace(/\n/g, '\r\n') : value;
  const r = await fetch(`/api/instances/${i.id}/apps/files?app=${encodeURIComponent(patchApp)}&path=${encodeURIComponent(e.path)}&stamp=${patchStamp()}&version=${e.version}`, {
    method: 'PUT', headers: { 'x-panel': '1', 'content-type': 'application/octet-stream' }, body: new TextEncoder().encode(body),
  }).catch(() => null);
  const d = await r?.json().catch(() => ({})) ?? {};
  if (!r?.ok) throw new Error(d.error ?? (r ? `Error ${r.status}` : 'No hay conexión con el panel.'));
  closePatchEditor();
  patchSaved([`${d.path} (editado)`], []);
  await loadPatch();
});

const deletePatchFile = attempt(async (path) => {
  if (!(await ask(`¿Borrar ${patchApp}/${path}?`, [
    'Se guarda una copia en panel-backups/.patches de la instancia antes de borrarlo.',
    'Si la app lo usa, fallará donde lo necesite hasta que lo vuelvas a subir.',
  ], 'Borrar', 'danger solid'))) return;
  const i = selected();
  await api(`/instances/${i.id}/apps/files?app=${encodeURIComponent(patchApp)}&path=${encodeURIComponent(path)}&stamp=${patchStamp()}`, 'DELETE');
  patchSaved([`${path} (borrado)`], []);
  await loadPatch();
});

// Muestra qué se cambió y, si hace falta, ofrece reiniciar la app.
function patchSaved(done, failed) {
  const i = selected();
  if (done.length) patchChanged = true;
  const note = $('#patch-note');
  note.className = `notice ${failed.length ? 'warn' : 'ok'}`;
  note.replaceChildren(
    ...(done.length ? [el('p', { textContent: `Listo: ${done.join(', ')}.` })] : []),
    ...(failed.length ? [el('p', { textContent: `No se subieron: ${failed.join('; ')}` })] : []),
    ...(done.length && i.running ? [el('p', { textContent: 'Las JSP y los archivos estáticos (.js, .css, .html) se ven al momento. Si cambiaste clases, .jar o archivos de WEB-INF, reinicia la app para que los cargue.' })] : []));
  note.hidden = false;
  const a = appsList.find((x) => x.name === patchApp);
  $('#patch-reload').hidden = !(patchChanged && i.running && a?.state !== 'stopped' && can('operator'));
  loadApps(i.id);
}

// No cerrar el diálogo con Esc o Cerrar si hay cambios sin guardar en el editor.
$('#patch-dialog').addEventListener('cancel', (e) => { if (patchDirty()) { e.preventDefault(); $('#patch-cancel').click(); } });
$('#patch-close').onclick = async () => {
  if (patchDirty() && !(await ask('¿Cerrar sin guardar?', [`Lo que escribiste en ${patchEdit.path} no se guardó.`], 'Cerrar sin guardar', 'danger solid'))) return;
  closePatchEditor();
  $('#patch-dialog').close();
};

$('#patch-upload-btn').onclick = () => { $('#patch-upload').value = ''; $('#patch-upload').click(); };
$('#patch-upload').onchange = attempt(async () => {
  const files = [...$('#patch-upload').files];
  if (!files.length) return;
  const i = selected(), where = patchDir ? `${patchDir}/` : '';
  if (!(await ask(`¿Subir ${files.length === 1 ? files[0].name : `${files.length} archivos`} a ${patchApp}/${where}?`, [
    el('ul', {}, ...files.map((f) => el('li', { textContent: `${where}${f.name} (${size(f.size)})` }))),
    'Los que ya existan se reemplazan, con una copia guardada en panel-backups/.patches de la instancia.',
  ], 'Subir'))) return;
  const stamp = patchStamp();
  const done = [], failed = [];
  for (const f of files) {
    const path = `${where}${f.name}`;
    const r = await fetch(`/api/instances/${i.id}/apps/files?app=${encodeURIComponent(patchApp)}&path=${encodeURIComponent(path)}&stamp=${stamp}`, {
      method: 'PUT', headers: { 'x-panel': '1', 'content-type': 'application/octet-stream' }, body: f,
    }).catch(() => null);
    const d = await r?.json().catch(() => ({})) ?? {};
    if (r?.ok) done.push(`${d.path}${d.replaced ? ' (reemplazado)' : ' (nuevo)'}`);
    else failed.push(`${path}: ${d.error ?? (r ? `Error ${r.status}` : 'No hay conexión con el panel.')}`);
  }
  patchSaved(done, failed);
  await loadPatch();
});

$('#patch-reload').onclick = async () => {
  await reloadApp(patchApp);
};

const removeApp = attempt(async (app, sessions) => {
  const i = selected();
  const forever = el('input', { type: 'checkbox' });
  const kept = el('p', { textContent: 'Su WAR y su carpeta pasan a un respaldo. La app sale de la lista y queda en Quitadas, desde donde se puede restaurar.' });
  const gone = el('p', { className: 'notice warn', hidden: true, textContent: 'Se borran el WAR, la carpeta y todos sus respaldos. No se podrá restaurar.' });
  forever.onchange = () => { kept.hidden = forever.checked; gone.hidden = !forever.checked; };
  const lines = [
    kept, gone,
    i.running ? 'Tomcat la descarga en unos segundos y deja de responder en su dirección.' : 'Tomcat está detenido: al iniciarlo ya no la cargará.',
  ];
  if (sessions > 0) lines.push(el('p', { className: 'notice warn', textContent: `Tiene ${sessions} ${sessions === 1 ? 'sesión activa' : 'sesiones activas'}: esos usuarios perderán lo que estaban haciendo.` }));
  if (can('admin')) lines.push(el('label', { className: 'check' }, forever, ' Borrar para siempre, sin guardar respaldo'));
  if (!(await ask(`¿Quitar ${app} de ${i.config.name}?`, lines, 'Quitar', 'danger solid', { text: app, when: forever }))) return;
  await api(`/instances/${i.id}/apps${forever.checked ? '/forever' : ''}?app=${encodeURIComponent(app)}`, 'DELETE');
  toast(forever.checked ? `${app} borrada.` : `${app} quitada. Puedes restaurarla desde Quitadas.`);
  loadApps(i.id);
});

let removedApps = [], appsList = [];
function renderRemoved() {
  const i = selected();
  if (!removedApps.length) { $('#removed-dialog').close(); return; }
  const locked = !i.running || !!i.op?.running;
  $('#removed-rows').replaceChildren(...removedApps.map((a) => {
    const pick = el('select', { ariaLabel: `Versión de ${a.name}`, disabled: locked },
      ...a.backups.map((b, n) => {
        const w = a.versions?.[b];
        const label = [stampDate(b), w?.version && `v${w.version}`, n === 0 && 'la última'].filter(Boolean).join(' · ');
        return el('option', { value: b, textContent: label });
      }));
    const back = need('operator', el('button', { className: 'primary', textContent: 'Restaurar', disabled: locked,
      title: i.running ? '' : 'Inicia Tomcat para restaurar.' }));
    back.onclick = () => { $('#removed-dialog').close(); restore(a.name, pick.value, a.restart); };
    const purge = need('admin', el('button', { className: 'danger', textContent: 'Borrar para siempre', disabled: !!i.op?.running }));
    purge.onclick = attempt(async () => {
      const yes = await ask(`¿Borrar ${a.name} para siempre?`,
        [`Se borran sus ${a.backups.length} ${a.backups.length === 1 ? 'respaldo' : 'respaldos'}. No se podrá restaurar.`], 'Borrar', 'danger solid');
      if (!yes) return;
      await api(`/instances/${i.id}/apps/backups?app=${encodeURIComponent(a.name)}`, 'DELETE');
      toast(`${a.name} borrada para siempre.`);
      await loadApps(i.id);
    });
    return el('tr', {}, el('td', { textContent: a.name }), el('td', { textContent: date(a.modified) || stampDate(a.backups[0]) }),
      el('td', { className: 'row-actions' }, pick, back, purge));
  }));
}
$('#removed-apps').onclick = () => { renderRemoved(); $('#removed-dialog').showModal(); };

let sessionsApp = null;
const openSessions = attempt(async (app) => {
  sessionsApp = app;
  $('#sessions-title').textContent = `Sesiones de ${app}`;
  $('#sessions-note').textContent = 'Cargando…';
  $('#sessions-rows').replaceChildren();
  if (!$('#sessions-dialog').open) $('#sessions-dialog').showModal();
  const ms = (t) => (t ? date(Math.floor(t / 1000)) : '');
  // Como el Manager: horas:minutos:segundos.
  const hms = (msec) => {
    if (msec == null || Number.isNaN(msec)) return '—';
    const t = Math.max(0, Math.round(msec / 1000));
    return [Math.floor(t / 3600), Math.floor(t / 60) % 60, t % 60].map((n) => String(n).padStart(2, '0')).join(':');
  };
  try {
    const d = await api(`/instances/${current}/sessions/detail?app=${encodeURIComponent(app)}`);
    const note = [d.total > d.sessions.length
      ? `${d.total} sesiones activas. Se muestran las ${d.sessions.length} con actividad más reciente de las primeras ${d.limit}.`
      : `${d.total} ${d.total === 1 ? 'sesión activa' : 'sesiones activas'}.`];
    if (d.timeout != null) note.push(`La app cierra una sesión tras ${d.timeout} min sin uso; el TTL se calcula con ese tiempo.`);
    note.push('Del id solo se muestra el comienzo: completo serviría para entrar como ese usuario.');
    $('#sessions-note').textContent = note.join(' ');
    const guess = (v) => (v ? el('span', { textContent: v }) : el('span', { className: 'muted', textContent: '—' }));
    $('#sessions-rows').replaceChildren(...d.sessions.map((s) => {
      const inactive = s.last ? d.now - s.last : null;
      const ttl = d.timeout != null && inactive != null ? d.timeout * 60000 - inactive : null;
      return el('tr', {},
        el('td', {}, el('code', { textContent: `${s.id}…` })),
        el('td', { textContent: d.kind ?? '—', className: d.kind ? '' : 'muted' }),
        el('td', {}, guess(s.locale)),
        el('td', {}, guess(s.user), s.source ? el('small', { textContent: `atributo ${s.source}` }) : null),
        el('td', { className: 'num', textContent: ms(s.created) }),
        el('td', { className: 'num', textContent: ms(s.last) }),
        el('td', { className: 'num', textContent: s.created && s.last ? hms(s.last - s.created) : '—' }),
        el('td', { className: 'num', textContent: hms(inactive) }),
        el('td', { className: 'num', textContent: hms(ttl) }),
        el('td', { className: 'row-actions' }, need('operator', el('button', { className: 'link', textContent: 'Cerrar', title: 'Cerrar esta sesión', onclick: () => expireSessions(s) }))));
    }));
    $('#sessions-expire-all').disabled = !d.total;
  } catch (e) {
    $('#sessions-note').textContent = e.message;
  }
});
$('#sessions-reload').onclick = () => openSessions(sessionsApp);

const expireSessions = attempt(async (s) => {
  const app = sessionsApp, i = selected();
  const who = s ? (s.user ? `la sesión de ${s.user}` : 'esta sesión') : 'todas las sesiones';
  if (!(await ask(`¿Cerrar ${who} en ${app}?`, [
    s ? 'Ese usuario tendrá que volver a entrar, y pierde lo que no haya guardado.' : 'Todos los usuarios de la app tendrán que volver a entrar, y pierden lo que no hayan guardado.',
  ], 'Cerrar', 'danger solid'))) return;
  const r = await api(`/instances/${i.id}/sessions/expire`, 'POST', { app, session: s ? s.id : null });
  toast(r.closed === 1 ? 'Se cerró 1 sesión.' : `Se cerraron ${r.closed} sesiones.`);
  await openSessions(app);
  loadApps(i.id);
});
$('#sessions-expire-all').onclick = () => expireSessions(null);

let warTarget = null;
function pickWar(app) {
  warTarget = app;
  $('#file').value = '';
  $('#file').click();
}
$('#new-war').onclick = () => pickWar(null);
$('#file').onchange = attempt(async () => {
  const file = $('#file').files[0], id = current;
  if (!file) return;
  if (!/\.war$/i.test(file.name)) throw new Error('Elige un archivo .war.');
  const staged = await uploadWar(id, warTarget ?? file.name.replace(/\.war$/i, ''), file);
  const i = instances.find((x) => x.id === id);
  if (!i) return;
  const lines = [
    `${file.name} (${size(staged.size)}${staged.war?.version ? `, versión ${staged.war.version}` : ''}) se instalará como ${staged.app}.`,
    staged.current && !staged.current.removed
      ? `Reemplaza ${staged.current.current?.version ? `la versión ${staged.current.current.version}` : `la versión del ${date(staged.current.modified)}`}. Se guardará un respaldo para poder volver.`
      : 'Es una aplicación nueva en esta instancia.',
  ];
  // Desde "Subir WAR nuevo" con un nombre que ya existe: que no pase desapercibido.
  if (!warTarget && staged.current && !staged.current.removed) {
    lines.unshift(el('p', { className: 'notice warn', textContent: `Ya hay una app llamada ${staged.app} en esta instancia. Este WAR la reemplazará.` }));
  }
  lines.push(staged.restart
    ? `Tomcat se reiniciará, porque ${staged.restart}: todas las aplicaciones de esta instancia dejarán de responder por un momento.`
    : 'Solo se recarga esta app: Tomcat y las demás apps siguen funcionando. Si la versión nueva no arranca, vuelve sola la anterior.');
  lines.push(...staged.warnings.map((w) => el('p', { className: 'notice warn', textContent: w })));
  const yes = await ask(`¿Desplegar ${staged.app} en ${i.config.name}?`, lines, 'Desplegar');
  await api(`/instances/${id}/upload/${staged.token}`, yes ? 'POST' : 'DELETE');
  await refresh();
});

// XMLHttpRequest porque fetch no informa el avance de la subida.
function uploadWar(id, app, file) {
  const box = $('#op'), bar = el('progress', { max: 100, value: 0 }), text = el('p', { textContent: `Subiendo ${file.name}` });
  uploading = true;
  box.hidden = false;
  box.className = 'op busy';
  box.dataset.key = '';
  const xhr = new XMLHttpRequest();
  box.replaceChildren(text, bar, el('button', { className: 'link', textContent: 'Cancelar', onclick: () => xhr.abort() }));
  render();
  return new Promise((ok, fail) => {
    xhr.open('PUT', `/api/instances/${id}/upload?app=${encodeURIComponent(app)}&file=${encodeURIComponent(file.name)}`);
    xhr.setRequestHeader('x-panel', '1');
    xhr.upload.onprogress = (e) => {
      bar.value = (e.loaded / e.total) * 100;
      if (e.loaded === e.total) text.textContent = `Revisando ${file.name}`;
    };
    xhr.onload = () => {
      let data = {};
      try { data = JSON.parse(xhr.responseText); } catch { /* sin detalle */ }
      if (xhr.status === 401) showLogin();
      xhr.status === 200 ? ok(data) : fail(new Error(data.error || `Error ${xhr.status}`));
    };
    xhr.onerror = () => fail(new Error('La subida se interrumpió.'));
    xhr.onabort = () => fail(new Error('Subida cancelada.'));
    xhr.send(file);
  }).finally(() => { uploading = false; box.hidden = true; box.dataset.key = ''; if (selected()) render(); });
}

const restore = attempt(async (app, stamp, restart) => {
  const i = selected();
  if (restart === undefined) restart = appsList.find((a) => a.name === app)?.restart ?? null;
  const lines = [`Volverá la versión que se guardó el ${stampDate(stamp)}. La actual también se respaldará.`];
  if (i.running && restart) lines.push(`Tomcat se reiniciará, porque ${restart}: todas las aplicaciones de esta instancia dejarán de responder por un momento.`);
  else if (i.running) lines.push('Solo se recarga esta app: Tomcat y las demás apps siguen funcionando. Si el respaldo no tiene WAR, Tomcat se reinicia.');
  const solid = i.running && restart ? 'warning solid' : 'primary';
  if (!(await ask(`¿Restaurar ${app} en ${i.config.name}?`, lines, 'Restaurar', solid))) return;
  await api(`/instances/${i.id}/restore`, 'POST', { app, backup: stamp });
  await refresh();
});

// ---------- Versiones de Tomcat ----------

let versionsTimer = null;
let available = null; // última versión de cada rama, pedida a Apache una vez por apertura

function mb(n) { return `${(n / 1048576).toFixed(1)} MB`; }

const DOWNLOAD_STATES = { preparando: 'Preparando', descargando: 'Descargando', verificando: 'Verificando el hash', descomprimiendo: 'Descomprimiendo' };

// Estado de una descarga en una celda: avance, o el botón para empezarla o reintentarla.
function downloadCell(cell, d, start) {
  if (d && d.state !== 'error') {
    cell.append(el('span', { textContent: DOWNLOAD_STATES[d.state] ?? d.state }));
    if (d.state === 'descargando') cell.append(d.total
      ? el('progress', { max: d.total, value: d.done, title: `${mb(d.done)} de ${mb(d.total)}` })
      : el('span', { className: 'muted', textContent: mb(d.done) }));
    return;
  }
  if (d?.error) cell.append(el('span', { className: 'form-error', textContent: d.error }));
  cell.append(el('button', { className: 'primary', textContent: d?.error ? 'Reintentar' : 'Descargar', onclick: start }));
}

const renderVersions = attempt(async () => {
  clearTimeout(versionsTimer);
  const { installed, downloads } = await api('/versions');
  const have = new Set(installed.map((v) => v.version));

  $('#installed-rows').replaceChildren(...(installed.length ? installed.map((v) => el('tr', {},
    el('td', { textContent: `Tomcat ${v.version}` }),
    el('td', { textContent: v.used_by.length ? v.used_by.join(', ') : 'Ninguna instancia', className: v.used_by.length ? '' : 'muted' }),
    el('td', { className: 'row-actions' }, el('button', { textContent: 'Crear instancia', onclick: () => openCreate(v.version) }), el('button', {
      className: 'danger', textContent: 'Borrar', disabled: v.used_by.length > 0,
      title: v.used_by.length ? 'Quita primero las instancias que la usan.' : '',
      onclick: () => removeVersion(v.version),
    }))))
    : [el('tr', {}, el('td', { colSpan: 3, className: 'muted', textContent: 'Todavía no hay versiones descargadas.' }))]));
  if (!installed.length && $('#available-box').hidden && view === 'config' && section === 'versions') showAvailable(true);

  if (available) {
    const javaOf = (v) => available.find((a) => v.startsWith(a.version.split('.').slice(0, 2).join('.') + '.'))?.java;
    // Las de la lista y, debajo, las versiones anteriores que se están descargando.
    const listed = available.map((v) => v.version);
    const extra = Object.keys(downloads).filter((v) => !listed.includes(v) && !have.has(v));
    $('#available-rows').replaceChildren(...[...listed, ...extra].map((version) => {
      const d = downloads[version];
      const cell = el('td', { className: 'row-actions' });
      if (have.has(version)) cell.append(el('span', { className: 'muted', textContent: 'Descargada' }));
      else downloadCell(cell, d, () => downloadVersion(version));
      return el('tr', {}, el('td', { textContent: `Tomcat ${version}` }), el('td', { textContent: `Java ${javaOf(version) ?? '?'}` }), cell);
    }));
  }
  const busy = Object.values(downloads).some((d) => d.state !== 'error');
  if (busy && view === 'config' && section === 'versions') versionsTimer = setTimeout(renderVersions, 1000);
  if (!busy && $('#create-dialog').open) fillCreateVersions(installed);
});

// Al abrir la sección solo se muestran las descargadas; las de Apache se piden al pulsar el botón.
function openVersions() {
  renderVersions();
  renderJava();
}

// ---------- Versiones de Java ----------

let javaTimer = null;
let javaAvailable = null;

// Las Java del panel como sugerencias en cada campo JAVA_HOME.
function fillJavaHomes(installed) {
  $('#java-homes').replaceChildren(...installed.map((j) => el('option', { value: j.path, label: `Java ${j.version} (descargada por el panel)` })));
}
const loadJavaHomes = async () => { try { fillJavaHomes((await api('/java')).installed); } catch { /* sin sugerencias */ } };

const renderJava = attempt(async () => {
  clearTimeout(javaTimer);
  const { installed, downloads } = await api('/java');
  fillJavaHomes(installed);
  $('#java-rows').replaceChildren(...(installed.length ? installed.map((j) => el('tr', {},
    el('td', { textContent: `Java ${j.version}` }),
    el('td', {}, el('code', { textContent: j.path })),
    el('td', { textContent: j.used_by.length ? j.used_by.join(', ') : 'Ninguna instancia', className: j.used_by.length ? '' : 'muted' }),
    el('td', { className: 'row-actions' }, el('button', {
      className: 'danger', textContent: 'Borrar', disabled: j.used_by.length > 0,
      title: j.used_by.length ? 'Cámbiales JAVA_HOME primero a las instancias que la usan.' : '',
      onclick: () => removeJava(j),
    }))))
    : [el('tr', {}, el('td', { colSpan: 4, className: 'muted', textContent: 'El panel todavía no descargó ninguna Java: las instancias usan la del servidor o la de su JAVA_HOME.' }))]));
  if (javaAvailable) {
    const have = new Set(installed.map((j) => j.major));
    $('#java-available-rows').replaceChildren(...javaAvailable.map((j) => {
      const cell = el('td', { className: 'row-actions' });
      const d = downloads[j.major];
      const plain = j.version.split(/[+-]/)[0];
      const same = installed.some((x) => x.version === plain);
      if (same && !d) cell.append(el('span', { className: 'muted', textContent: 'Descargada' }));
      else downloadCell(cell, d, () => downloadJava(j.major));
      const label = `Java ${j.major} (${plain})${have.has(j.major) && !same ? ', más nueva que la descargada' : ''}`;
      return el('tr', {}, el('td', { textContent: label }), el('td', { textContent: mb(j.size) }), cell);
    }));
  }
  const busy = Object.values(downloads).some((d) => d.state !== 'error');
  if (busy && view === 'config' && section === 'versions') javaTimer = setTimeout(renderJava, 1000);
});

async function showJavaAvailable(open) {
  $('#java-available-box').hidden = !open;
  $('#java-more').setAttribute('aria-expanded', String(open));
  $('#java-more').textContent = open ? 'Ocultar disponibles' : 'Descargar Java';
  if (!open || javaAvailable) { renderJava(); return; }
  $('#java-available-rows').replaceChildren(el('tr', {}, el('td', { colSpan: 3, className: 'muted', textContent: 'Consultando Adoptium…' })));
  try {
    javaAvailable = await api('/java/available');
  } catch (e) {
    $('#java-available-rows').replaceChildren(el('tr', {}, el('td', { colSpan: 3, className: 'form-error', textContent: e.message })));
    return;
  }
  renderJava();
}
$('#java-more').onclick = () => showJavaAvailable($('#java-available-box').hidden);

const downloadJava = attempt(async (major) => {
  await api(`/java/${major}`, 'POST');
  renderJava();
});

const removeJava = attempt(async (j) => {
  if (!(await ask(`¿Borrar Java ${j.version}?`, ['Se borra su carpeta de la carpeta del panel. Puedes volver a descargarla.'], 'Borrar', 'danger solid'))) return;
  await api(`/java/${encodeURIComponent(j.folder)}`, 'DELETE');
  renderJava();
});

async function showAvailable(open = true) {
  $('#available-box').hidden = !open;
  $('#versions-more').setAttribute('aria-expanded', String(open));
  $('#versions-more').textContent = open ? 'Ocultar disponibles' : 'Descargar otra versión';
  $('#versions-more').classList.toggle('primary', !open);
  if (!open || available) { renderVersions(); return; }
  $('#available-rows').replaceChildren(el('tr', {}, el('td', { colSpan: 3, className: 'muted', textContent: 'Consultando Apache…' })));
  try {
    available = await api('/versions/available');
  } catch (e) {
    $('#available-rows').replaceChildren(el('tr', {}, el('td', { colSpan: 3, className: 'form-error', textContent: e.message })));
    return;
  }
  renderVersions();
}
$('#versions-more').onclick = () => showAvailable($('#available-box').hidden);


const downloadVersion = attempt(async (v) => {
  await api(`/versions/${v}`, 'POST');
  renderVersions();
});

const removeVersion = attempt(async (v) => {
  if (!(await ask(`¿Borrar Tomcat ${v}?`, ['Se borran sus archivos de la carpeta del panel. Puedes volver a descargarla.'], 'Borrar', 'danger solid'))) return;
  await api(`/versions/${v}`, 'DELETE');
  renderVersions();
});

// ---------- Crear instancia ----------

const createForm = $('#create-form');

function fillCreateVersions(installed) {
  const pick = createForm.elements.version, before = pick.value;
  pick.replaceChildren(...installed.map((v) => el('option', { value: v.version, textContent: `Tomcat ${v.version}` })));
  if (installed.some((v) => v.version === before)) pick.value = before;
  $('#create-none').hidden = installed.length > 0;
  pick.disabled = installed.length === 0;
  createForm.querySelector('.primary').disabled = installed.length === 0;
  const v = installed.find((x) => x.version === pick.value);
  $('#create-java').textContent = v ? `Necesita Java ${v.java} o superior.` : '';
  createForm.dataset.java = JSON.stringify(Object.fromEntries(installed.map((x) => [x.version, x.java])));
}
createForm.elements.version.onchange = () => {
  const java = JSON.parse(createForm.dataset.java || '{}')[createForm.elements.version.value];
  $('#create-java').textContent = java ? `Necesita Java ${java} o superior.` : '';
};


const openCreate = attempt(async (version) => {
  createForm.reset();
  loadJavaHomes();
  createForm.querySelector('.form-error').textContent = '';
  const { installed } = await api('/versions');
  fillCreateVersions(installed);
  if (typeof version === 'string') { createForm.elements.version.value = version; createForm.elements.version.onchange(); }
  $('#create-dialog').showModal();
});

$('#create-versions').onclick = async () => { $('#create-dialog').close(); await openConfig('versions'); showAvailable(true); };

createForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const button = createForm.querySelector('.primary');
  const error = createForm.querySelector('.form-error');
  error.textContent = '';
  button.disabled = true;
  button.textContent = 'Creando…';
  try {
    const body = { name: createForm.elements.name.value, version: createForm.elements.version.value, java_home: createForm.elements.java_home.value };
    const { id, port } = await api('/instances/create', 'POST', body);
    $('#create-dialog').close();
    current = null;
    await refresh();
    select(id);
    toast(`Instancia creada en el puerto ${port}. Ya puedes iniciarla.`);
  } catch (err) {
    error.textContent = err.message;
  }
  button.disabled = false;
  button.textContent = 'Crear';
});

// ---------- Pestañas ----------

const TABS = ['apps', 'console', 'metrics', 'users', 'settings', 'conf'];
const tabNow = () => TABS.find((t) => $(`#tab-${t}`).getAttribute('aria-selected') === 'true');

function showTab(name) {
  for (const t of TABS) {
    const on = t === name;
    $(`#tab-${t}`).setAttribute('aria-selected', on);
    $(`#tab-${t}`).tabIndex = on ? 0 : -1;
    $(`#${t}-panel`).hidden = !on;
  }
  if (name === 'console' && follow) log.scrollTop = log.scrollHeight;
  if (name === 'conf' && confFor !== current) loadConfFiles();
  if (name === 'users' && usersFor !== current) loadUsers();
  if (name === 'settings' && settingsFor !== current) loadSettings();
  if (name === 'metrics') loadMetrics(); else clearTimeout(metricsTimer);
}
for (const t of TABS) $(`#tab-${t}`).onclick = () => showTab(t);
$('.tabs').addEventListener('keydown', (e) => {
  if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return;
  const n = TABS.indexOf(tabNow()) + (e.key === 'ArrowRight' ? 1 : -1);
  const next = TABS[(n + TABS.length) % TABS.length];
  showTab(next);
  $(`#tab-${next}`).focus();
});

// ---------- Métricas ----------

let metricsData = null, metricsTimer = null;
const SVG = 'http://www.w3.org/2000/svg';
const svg = (tag, attrs = {}) => {
  const n = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) n.setAttribute(k, v);
  return n;
};
const hhmm = (t) => new Date(t * 1000).toLocaleTimeString('es', { hour: '2-digit', minute: '2-digit' });
const pct = (v) => `${v < 10 ? v.toFixed(1) : Math.round(v)} %`;

async function loadMetrics() {
  clearTimeout(metricsTimer);
  const id = current;
  if (!id) return;
  const hours = document.querySelector('[name=metrics-range]:checked').value;
  try {
    const d = await api(`/instances/${id}/metrics?hours=${hours}`);
    if (id !== current) return;
    metricsData = d;
    drawMetrics();
  } catch (err) {
    $('#metrics-empty').hidden = false;
    $('#metrics-empty').textContent = err.message;
  }
  // Mientras la pestaña está abierta, se actualiza con cada muestra nueva.
  if (tabNow() === 'metrics' && view === 'instances') metricsTimer = setTimeout(loadMetrics, 15000);
}
document.querySelectorAll('[name=metrics-range]').forEach((r) => (r.onchange = loadMetrics));

function drawMetrics() {
  const d = metricsData;
  if (!d) return;
  const pts = d.points;
  const since = Math.max(d.since, d.now - d.hours * 3600);
  const fresh = pts.length && d.now - pts[pts.length - 1][0] <= d.interval * 3;
  $('#metrics-hint').textContent = `Una muestra cada ${d.interval} segundos mientras Tomcat está encendido. ${d.cpus} ${d.cpus === 1 ? 'núcleo' : 'núcleos'} y ${size(d.total_mem)} en el servidor.`
    + (d.since > d.now - d.hours * 3600 ? ` El historial empieza cuando arrancó el panel, a las ${hhmm(d.since)}.` : '');
  // Detenido, la gráfica se oculta: con las últimas muestras parecería que sigue encendido.
  const stopped = !selected()?.running;
  const empty = stopped || !pts.length;
  $('#metrics-empty').hidden = !empty;
  $('#metrics-empty').textContent = stopped ? 'Tomcat está detenido. Las métricas se muestran mientras está encendido.'
    : empty ? 'Juntando las primeras muestras: en unos segundos aparece la gráfica.' : '';
  $('#metrics-panel .chart-grid').hidden = empty;
  $('#metrics-table').hidden = empty;
  if (empty) return;

  const cpu = pts.map((p) => p[1]), mem = pts.map((p) => p[2]);
  const avg = (a) => a.reduce((s, v) => s + v, 0) / a.length;
  const stats = (box, now, average, peak) => box.replaceChildren(
    ...[['Ahora', now], ['Promedio', average], ['Máximo', peak]].map(([k, v]) => el('span', {}, el('small', { textContent: k }), el('strong', { textContent: v }))),
  );
  stats($('#chart-cpu .chart-stats'), fresh ? pct(cpu[cpu.length - 1]) : 'Apagado', pct(avg(cpu)), pct(Math.max(...cpu)));
  stats($('#chart-mem .chart-stats'), fresh ? size(mem[mem.length - 1]) : 'Apagado', size(avg(mem)), size(Math.max(...mem)));

  const cpuTop = Math.min(100, niceTop(Math.max(10, Math.max(...cpu) * 1.2)));
  drawChart($('#chart-cpu .chart'), pts, 1, { from: since, to: d.now, top: cpuTop, label: pct, axis: (v) => `${+v.toFixed(1)} %`, step: d.hours * 3600 / 360, name: 'CPU' });
  const memPeak = Math.max(...mem);
  const heapShown = d.heap && d.heap <= memPeak * 2.5;
  // Tope redondo en MB o GB, no en bytes, para que el eje diga 250 MB y no 238.4 MB.
  const MB = 1048576, wantMb = Math.max(memPeak * 1.2, heapShown ? d.heap * 1.08 : 0) / MB;
  const memTop = (wantMb >= 1024 ? niceTop(wantMb / 1024) * 1024 : niceTop(wantMb)) * MB;
  const memAxis = (v) => v >= 1024 * MB ? `${+(v / 1024 / MB).toFixed(2)} GB` : `${+(v / MB).toFixed(0)} MB`;
  drawChart($('#chart-mem .chart'), pts, 2, {
    from: since, to: d.now, top: memTop, label: size, axis: memAxis, step: d.hours * 3600 / 360, name: 'Memoria',
    ref: heapShown ? { value: d.heap, text: `Máximo de Java (-Xmx): ${size(d.heap)}` } : null,
  });
  $('#chart-mem figcaption h3').title = 'Memoria que usa el proceso de Java en el sistema: el heap más lo que Java necesita aparte.';
  drawSessions(d, since);
  if ($('#metrics-table').open) fillMetricsTable();
}

// Total de sesiones en el tiempo; el detalle por app va en el globo y en la tabla de abajo.
function drawSessions(d, since) {
  const card = $('#chart-sessions'), s = d.sessions, note = card.querySelector('.session-note');
  const pts = s.points.map((p) => [p[0], p[1].reduce((a, b) => a + b, 0)]);
  const byTime = new Map(s.points.map((p) => [p[0], p[1]]));
  const has = pts.length > 0;
  note.hidden = has && !s.note;
  note.textContent = s.note ?? (has ? '' : 'Todavía no hay sesiones anotadas: el panel las pide al Manager una vez por minuto mientras Tomcat está encendido.');
  card.querySelector('.chart').hidden = !has;
  card.querySelector('.session-apps').hidden = !has || !s.apps.length;
  const fresh = has && d.now - pts[pts.length - 1][0] <= s.every * 2.5;
  const total = pts.map((p) => p[1]);
  const whole = (v) => `${Math.round(v)}`;
  const avg = (a) => a.reduce((x, y) => x + y, 0) / a.length;
  card.querySelector('.chart-stats').replaceChildren(...(has ? [['Ahora', fresh ? whole(total[total.length - 1]) : 'Sin dato'], ['Promedio', avg(total).toFixed(1)], ['Máximo', whole(Math.max(...total))]] : [])
    .map(([k, v]) => el('span', {}, el('small', { textContent: k }), el('strong', { textContent: v }))));
  if (!has) return;
  const top = niceTop(Math.max(5, Math.max(...total) * 1.2));
  drawChart(card.querySelector('.chart'), pts, 1, {
    from: since, to: d.now, top, interval: s.every, step: d.hours * 3600 / 360, name: 'Sesiones',
    label: (v) => `${Math.round(v)} ${Math.round(v) === 1 ? 'sesión' : 'sesiones'}`, axis: (v) => `${+v.toFixed(1)}`,
    detail: (p) => {
      const per = (byTime.get(p[0]) ?? []).map((n, i) => [s.apps[i], n]).filter(([, n]) => n > 0).sort((a, b) => b[1] - a[1]);
      const shown = per.slice(0, 4).map(([a, n]) => `${a}: ${n}`);
      if (per.length > 4) shown.push(`y ${per.length - 4} más`);
      return shown;
    },
  });
  // Por app: ahora, promedio y máximo del rango, la de más sesiones primero.
  const rows = s.apps.map((a, i) => {
    const vals = s.points.map((p) => p[1][i]);
    return { a, now: fresh ? vals[vals.length - 1] : null, avg: avg(vals), max: Math.max(...vals) };
  }).sort((x, y) => y.max - x.max || x.a.localeCompare(y.a));
  card.querySelector('.session-apps tbody').replaceChildren(...rows.map((r) => el('tr', {},
    el('td', { textContent: r.a }), el('td', { className: 'num', textContent: r.now ?? '—' }),
    el('td', { className: 'num', textContent: r.avg.toFixed(1) }), el('td', { className: 'num', textContent: r.max }))));
}

// Un tope redondo para el eje: 1, 2 o 5 por una potencia de 10.
function niceTop(v) {
  if (v <= 0) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  return [1, 2, 2.5, 5, 10].map((m) => m * p).find((x) => x >= v);
}

function drawChart(box, pts, col, o) {
  const W = Math.max(280, box.clientWidth), H = 190, L = 58, R = 12, T = 12, B = 24;
  const x = (t) => L + ((t - o.from) / Math.max(1, o.to - o.from)) * (W - L - R);
  const y = (v) => T + (1 - v / o.top) * (H - T - B);
  const s = svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, class: 'chart-svg' });
  // Rejilla y eje: tres líneas suaves con su valor.
  for (const f of [0, 0.5, 1]) {
    const v = o.top * f, yy = y(v);
    s.append(svg('line', { x1: L, x2: W - R, y1: yy, y2: yy, class: f === 0 ? 'chart-base' : 'chart-grid-line' }));
    const t = svg('text', { x: L - 8, y: yy + 4, class: 'chart-axis', 'text-anchor': 'end' }); t.textContent = o.axis(v); s.append(t);
  }
  // Marcas de hora redondas según el rango.
  const span = o.to - o.from, every = span <= 3600 ? 900 : span <= 6 * 3600 ? 3600 : 4 * 3600;
  for (let t = Math.ceil(o.from / every) * every; t <= o.to; t += every) {
    const tx = svg('text', { x: x(t), y: H - 6, class: 'chart-axis', 'text-anchor': 'middle' }); tx.textContent = hhmm(t); s.append(tx);
  }
  // Línea y área, cortadas donde no hay muestras (Tomcat apagado).
  const gap = Math.max(o.step, o.interval ?? 15) * 2.5;
  const runs = [];
  pts.forEach((p, i) => { if (!i || p[0] - pts[i - 1][0] > gap) runs.push([]); runs[runs.length - 1].push(p); });
  for (const run of runs) {
    const line = run.map((p, i) => `${i ? 'L' : 'M'}${x(p[0]).toFixed(1)},${y(p[col]).toFixed(1)}`).join('');
    if (run.length > 1) s.append(svg('path', { d: `${line}L${x(run[run.length - 1][0]).toFixed(1)},${y(0)}L${x(run[0][0]).toFixed(1)},${y(0)}Z`, class: 'chart-area' }));
    s.append(svg('path', { d: line, class: 'chart-line' }));
    if (run.length === 1) s.append(svg('circle', { cx: x(run[0][0]), cy: y(run[0][col]), r: 3, class: 'chart-dot' }));
  }
  if (o.ref) {
    const ry = y(o.ref.value);
    s.append(svg('line', { x1: L, x2: W - R, y1: ry, y2: ry, class: 'chart-ref' }));
    const t = svg('text', { x: W - R, y: ry - 6, class: 'chart-axis', 'text-anchor': 'end' }); t.textContent = o.ref.text; s.append(t);
  }
  // Cruz y globo al pasar el mouse.
  const cross = svg('line', { y1: T, y2: H - B, class: 'chart-cross', visibility: 'hidden' });
  const dot = svg('circle', { r: 4.5, class: 'chart-hover', visibility: 'hidden' });
  s.append(cross, dot);
  const tip = el('div', { className: 'chart-tip', hidden: true });
  const hit = svg('rect', { x: L, y: T, width: W - L - R, height: H - T - B, fill: 'transparent' });
  s.append(hit);
  hit.addEventListener('pointermove', (e) => {
    const r = s.getBoundingClientRect(), px = (e.clientX - r.left) * (W / r.width);
    let best = pts[0];
    for (const p of pts) if (Math.abs(x(p[0]) - px) < Math.abs(x(best[0]) - px)) best = p;
    const bx = x(best[0]), by = y(best[col]);
    for (const [n, a] of [[cross, { x1: bx, x2: bx }], [dot, { cx: bx, cy: by }]]) { for (const [k, v] of Object.entries(a)) n.setAttribute(k, v); n.setAttribute('visibility', 'visible'); }
    tip.replaceChildren(el('small', { textContent: hhmm(best[0]) }), el('strong', { textContent: o.label(best[col]) }),
      ...(o.detail ? o.detail(best).map((t) => el('span', { className: 'tip-line', textContent: t })) : []));
    tip.hidden = false;
    const left = (bx / W) * r.width;
    tip.style.left = `${Math.min(Math.max(left, 50), r.width - 50)}px`;
    tip.style.top = `${(by / H) * r.height}px`;
  });
  hit.addEventListener('pointerleave', () => { cross.setAttribute('visibility', 'hidden'); dot.setAttribute('visibility', 'hidden'); tip.hidden = true; });
  const values = pts.map((p) => p[col]);
  box.setAttribute('aria-label', `${o.name} de ${hhmm(o.from)} a ${hhmm(o.to)}: entre ${o.label(Math.min(...values))} y ${o.label(Math.max(...values))}.`);
  box.replaceChildren(s, tip);
}

function fillMetricsTable() {
  const pts = metricsData?.points ?? [];
  $('#metrics-table tbody').replaceChildren(...pts.slice().reverse().map((p) => el('tr', {},
    el('td', { textContent: new Date(p[0] * 1000).toLocaleString('es', { day: '2-digit', month: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' }) }),
    el('td', { className: 'num', textContent: pct(p[1]) }),
    el('td', { className: 'num', textContent: size(p[2]) }),
  )));
}
$('#metrics-table').addEventListener('toggle', () => { if ($('#metrics-table').open) fillMetricsTable(); });
new ResizeObserver(() => { if (tabNow() === 'metrics' && metricsData) drawMetrics(); }).observe($('#metrics-panel'));

// ---------- Consola ----------

const log = $('#log');
let follow = true;

// Los logs de Tomcat rotan por día (catalina.2026-12-26.log): se elige el tipo y,
// si hace falta, la fecha, en vez de una lista larga con todos los archivos.
const LOG_NAMES = {
  'panel-console.log': 'Consola de Tomcat',
  'catalina.out': 'Consola de Tomcat (catalina.out)',
  catalina: 'Tomcat (catalina)',
  localhost: 'Errores de las apps (localhost)',
  localhost_access_log: 'Accesos (localhost_access_log)',
  manager: 'Manager',
  'host-manager': 'Host Manager',
};
function logKind(file) {
  const m = file.match(/^(.*?)[._-]?(\d{4}-\d{2}-\d{2})(.*)$/);
  if (!m) return { type: file, date: null };
  return { type: m[1] + (m[3] && m[3] !== '.log' && m[3] !== '.txt' ? m[3] : ''), date: m[2] };
}
let logGroups = new Map();  // tipo -> [{ file, date }], la fecha más nueva primero
const logFile = () => {
  const list = logGroups.get($('#log-type').value) ?? [];
  return list.length > 1 ? $('#log-date').value : list[0]?.file ?? '';
};
const dayText = (d) => {
  const today = new Date().toISOString().slice(0, 10);
  const when = new Date(`${d}T12:00:00`).toLocaleDateString('es', { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' });
  return d === today ? `Hoy (${when})` : when;
};
function fillLogDates(keep) {
  const list = logGroups.get($('#log-type').value) ?? [];
  const pick = $('#log-date');
  pick.replaceChildren(...list.map((f) => el('option', { value: f.file, textContent: f.date ? dayText(f.date) : f.file })));
  pick.hidden = list.length < 2;
  if (keep && list.some((f) => f.file === keep)) pick.value = keep;
}

const loadLogFiles = attempt(async (id) => {
  const data = await api(`/instances/${id}/logs`);
  if (id !== current) return;
  const before = logFile();
  logGroups = new Map();
  for (const file of data.files) {
    const { type, date } = logKind(file);
    if (!logGroups.has(type)) logGroups.set(type, []);
    logGroups.get(type).push({ file, date });
  }
  for (const list of logGroups.values()) list.sort((a, b) => (b.date ?? '').localeCompare(a.date ?? ''));
  // Primero el log principal, después los de Tomcat en orden conocido, y el resto.
  const order = Object.keys(LOG_NAMES);
  const types = [...logGroups.keys()].sort((a, b) => {
    const ia = order.indexOf(a), ib = order.indexOf(b);
    return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib) || a.localeCompare(b);
  });
  const want = data.files.includes(before) && stream ? before : data.default ?? '';
  $('#log-type').replaceChildren(...types.map((t) => {
    const n = logGroups.get(t).length;
    return el('option', { value: t, textContent: `${LOG_NAMES[t] ?? t}${n > 1 ? ` · ${n} días` : ''}` });
  }));
  if (want) $('#log-type').value = logKind(want).type;
  fillLogDates(want);
  if (!logFile()) log.replaceChildren(el('div', { className: 'muted', textContent: 'Todavía no hay logs. Aparecerán cuando inicies Tomcat.' }));
  else if (!stream || logFile() !== before) openLog();
  syncLogDownload();
});

function closeLog() {
  stream?.close();
  stream = null;
  paused = false;
  resetLog();
}

function openLog() {
  closeLog();
  const file = logFile();
  syncLogDownload();
  if (!file) return;
  follow = true;
  stream = new EventSource(`/api/instances/${current}/logs/stream?file=${encodeURIComponent(file)}`);
  stream.onopen = () => resetLog(); // al reconectar, el servidor reenvía el final del archivo
  stream.onmessage = (e) => addLines(JSON.parse(e.data));
}

// Cada mensaje del log es una entrada: su primera línea y las que la siguen, como la traza de
// una excepción. Así una excepción se ve, se filtra y se salta entera.
let lastEntry = null, logLines = 0;
let paused = false, pending = [];
const TRACE_SHOWN = 4;  // líneas «at» visibles por bloque antes de «ver la traza completa»

// Sigue al mensaje anterior: sangría (las «at …» y «... 5 more»), «Caused by:», o la clase de la
// excepción justo debajo de un error o un aviso del log (java.lang.IllegalStateException: …), como
// lo escribe Tomcat. Debajo de una línea cualquiera, la excepción (un printStackTrace) empieza la suya.
const isContinuation = (text, entry) => /^\s|^(Caused by|Suppressed):/.test(text)
  || (entry.classList.contains('error') || entry.classList.contains('warn')) && entry.lines === 1 && /^([a-z_$][\w$]*\.)+[A-Z][\w$]*(Exception|Error|Throwable)\b(:|$)/.test(text);
const lineLevel = (text) => /\b(SEVERE|GRAVE|ERROR|FATAL)\b/.test(text) ? 'error' : /\b(WARNING|ADVERTENCIA|WARN)\b/.test(text) ? 'warn' : '';
const isAt = (text) => /^\s+(at |\.\.\. \d+ more)/.test(text);

function newEntry(text) {
  const entry = el('div', { className: `entry ${lineLevel(text)}` });
  entry.lines = 0;
  entry.ats = 0;  // líneas «at» del bloque actual (se reinicia en cada Caused by)
  return entry;
}

function addLine(entry, text) {
  const line = el('div', { textContent: text || ' ' });
  if (isAt(text)) {
    entry.ats++;
    if (entry.ats > TRACE_SHOWN) { line.className = 'more'; entry.hiddenLines = (entry.hiddenLines ?? 0) + 1; }
  } else if (entry.lines) {
    entry.ats = 0;
    if (/^(Caused by|Suppressed):/.test(text.trim())) line.className = 'cause';
  }
  // Una traza de Java es un error aunque la línea que la originó no diga SEVERE (un printStackTrace).
  if (isAt(text) && !entry.classList.contains('warn')) entry.classList.add('error');
  if (isAt(text)) entry.classList.add('trace');
  const toggle = entry.querySelector(':scope > .toggle');
  if (toggle) toggle.before(line); else entry.append(line);
  entry.lines++;
  logLines++;
}

// El botón «ver la traza completa» de una entrada, con cuántas líneas oculta.
function syncToggle(entry) {
  if (!entry.hiddenLines) return;
  let toggle = entry.querySelector(':scope > .toggle');
  if (!toggle) {
    toggle = el('button', { type: 'button', className: 'toggle link', onclick: () => { entry.classList.toggle('open'); syncToggle(entry); } });
    entry.append(toggle);
  }
  toggle.textContent = entry.classList.contains('open') ? 'Ocultar la traza' : `Ver la traza completa (${entry.hiddenLines} líneas más)`;
}

function entryVisible(entry) {
  const filter = $('#log-filter').value.toLowerCase();
  if ($('#log-errors').checked && !entry.classList.contains('error') && !entry.classList.contains('trace')) return false;
  return !filter || entry.textContent.toLowerCase().includes(filter);
}

function addLines(lines) {
  if (paused) {
    pending.push(...lines);
    if (pending.length > MAX_LINES) pending.splice(0, pending.length - MAX_LINES);
    syncPause();
    return;
  }
  const touched = new Set();
  for (const text of lines) {
    if (!lastEntry || !isContinuation(text, lastEntry)) {
      lastEntry = newEntry(text);
      log.append(lastEntry);
    }
    addLine(lastEntry, text);
    touched.add(lastEntry);
  }
  for (const entry of touched) {
    syncToggle(entry);
    entry.hidden = !entryVisible(entry);
  }
  while (logLines > MAX_LINES && log.firstElementChild) {
    logLines -= log.firstElementChild.lines ?? 1;
    if (log.firstElementChild === lastEntry) lastEntry = null;
    log.firstElementChild.remove();
  }
  syncErrors();
  if (follow) log.scrollTop = log.scrollHeight;
}

function resetLog() {
  log.replaceChildren();
  lastEntry = null;
  logLines = 0;
  pending = [];
  syncErrors();
  syncPause();
}

const errorEntries = () => [...log.children].filter((e) => !e.hidden && (e.classList.contains('error') || e.classList.contains('trace')));

function syncErrors() {
  const n = errorEntries().length;
  $('#log-count').textContent = n ? `${n} ${n === 1 ? 'error' : 'errores'}${$('#log-filter').value ? ' con el filtro' : ''}` : '';
  $('#log-prev').disabled = $('#log-next').disabled = !n;
}

// Salta al error siguiente o al anterior respecto de lo que se ve arriba de la consola.
function jumpError(dir) {
  const list = errorEntries();
  if (!list.length) return;
  const top = log.scrollTop + 1;
  const offset = (e) => e.offsetTop - log.offsetTop;
  const target = dir > 0
    ? list.find((e) => offset(e) > top + 4) ?? list[0]
    : list.findLast((e) => offset(e) < top - 4) ?? list.at(-1);
  log.scrollTop = offset(target) - 8;
  target.classList.remove('flash');
  void target.offsetWidth;  // reinicia la animación
  target.classList.add('flash');
}

function syncPause() {
  const b = $('#log-pause');
  b.setAttribute('aria-pressed', String(paused));
  b.classList.toggle('primary', paused);
  b.textContent = !paused ? 'Pausar' : pending.length ? `Reanudar · ${pending.length} ${pending.length === 1 ? 'línea nueva' : 'líneas nuevas'}` : 'Reanudar';
}

function setPaused(on) {
  paused = on;
  if (!on && pending.length) {
    const lines = pending;
    pending = [];
    addLines(lines);
  }
  syncPause();
}

log.addEventListener('scroll', () => {
  follow = log.scrollHeight - log.scrollTop - log.clientHeight < 40;
  $('#log-bottom').hidden = follow;
});
$('#log-bottom').onclick = () => { log.scrollTop = log.scrollHeight; };
$('#log-type').onchange = () => { fillLogDates(); openLog(); };
$('#log-date').onchange = openLog;
$('#log-pause').onclick = () => setPaused(!paused);
$('#log-next').onclick = () => jumpError(1);
$('#log-prev').onclick = () => jumpError(-1);
// N y Mayús + N saltan entre errores con el foco en la consola.
log.addEventListener('keydown', (e) => {
  if (e.key.toLowerCase() !== 'n' || e.ctrlKey || e.metaKey || e.altKey) return;
  e.preventDefault();
  jumpError(e.shiftKey ? -1 : 1);
});
function refilterLog() {
  for (const entry of log.children) if (entry.classList.contains('entry')) entry.hidden = !entryVisible(entry);
  syncErrors();
  if (follow) log.scrollTop = log.scrollHeight;
}
$('#log-errors').onchange = refilterLog;

const logUrl = (id, file) => `/api/instances/${id}/logs/download?file=${encodeURIComponent(file)}`;
// El enlace de descarga sigue al log que está abierto.
function syncLogDownload() {
  const file = logFile(), a = $('#log-download');
  a.hidden = !file;
  if (file) a.href = logUrl(current, file);
}

// ---------- Archivos de log: descargar y borrar ----------

let logsData = null;
const logsPicked = () => [...$('#logs-rows').querySelectorAll('input[type=checkbox]:checked')].map((c) => c.value);

function syncLogsPick() {
  const boxes = [...$('#logs-rows').querySelectorAll('input[type=checkbox]:not(:disabled)')];
  const picked = boxes.filter((c) => c.checked);
  const bytes = logsData.files.filter((f) => picked.some((c) => c.value === f.name)).reduce((n, f) => n + f.size, 0);
  $('#logs-delete').disabled = !picked.length;
  $('#logs-delete').textContent = picked.length ? `Borrar ${picked.length} (${size(bytes)})` : 'Borrar elegidos';
  $('#logs-all').disabled = !boxes.length;
  $('#logs-all').checked = !!boxes.length && picked.length === boxes.length;
  $('#logs-all').indeterminate = picked.length > 0 && picked.length < boxes.length;
}

const openLogFiles = attempt(async (id = current) => {
  const data = await api(`/instances/${id}/logs/files`);
  logsData = { ...data, id };
  const total = data.files.reduce((n, f) => n + f.size, 0);
  $('#logs-hint').textContent = `Lo que hay en ${data.folder}: ${data.files.length} ${data.files.length === 1 ? 'archivo' : 'archivos'}, ${size(total)}. Los comprimidos no se pueden ver en la consola, pero sí descargar.`
    + (data.keep_days ? ` Los de más de ${data.keep_days} días se borran solos.` : '');
  $('#logs-rows').replaceChildren(...(data.files.length ? data.files.map((f) => {
    const kind = LOG_NAMES[logKind(f.name).type];
    const pick = el('input', { type: 'checkbox', value: f.name, disabled: f.in_use, onchange: syncLogsPick,
      title: f.in_use ? 'En uso: Tomcat lo puede estar escribiendo.' : '', ariaLabel: `Elegir ${f.name}` });
    return el('tr', {},
      need('admin', el('td', { className: 'pick' }, pick)),
      el('td', {}, el('span', { textContent: f.name }), (kind || f.in_use) ? el('small', { textContent: [kind, f.in_use && 'en uso'].filter(Boolean).join(' · ') }) : null),
      el('td', { textContent: date(f.modified) }),
      el('td', { className: 'num', textContent: size(f.size) }),
      el('td', { className: 'row-actions' }, el('a', { className: 'button', textContent: 'Descargar', download: '', href: logUrl(id, f.name) })));
  }) : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: 'Todavía no hay logs. Aparecerán cuando inicies Tomcat.' }))]));
  syncLogsPick();
  if (!$('#logs-dialog').open) $('#logs-dialog').showModal();
});
$('#log-files').onclick = () => openLogFiles();

$('#logs-all').onchange = (e) => {
  for (const c of $('#logs-rows').querySelectorAll('input[type=checkbox]:not(:disabled)')) c.checked = e.target.checked;
  syncLogsPick();
};

async function deleteLogs(body, title, lines) {
  if (!(await ask(title, [...lines, 'No se pueden recuperar: si los necesitas, descárgalos antes.'], 'Borrar', 'danger solid'))) return;
  const r = await api(`/instances/${logsData.id}/logs/delete`, 'POST', body);
  toast(r.files ? `Borré ${r.files} ${r.files === 1 ? 'log' : 'logs'} (${size(r.bytes)}).` : 'No había logs para borrar.');
  if (r.failed.length) await ask('Algunos no se pudieron borrar', r.failed, 'Entendido');
  openLogFiles(logsData.id);
  if (tabNow() === 'settings') loadSettings();
}

$('#logs-delete').onclick = attempt(async () => {
  const files = logsPicked();
  const bytes = logsData.files.filter((f) => files.includes(f.name)).reduce((n, f) => n + f.size, 0);
  await deleteLogs({ files }, `¿Borrar ${files.length} ${files.length === 1 ? 'log' : 'logs'}?`,
    [`Se borran ${files.length === 1 ? files[0] : `${files.length} archivos`} de logs/, ${size(bytes)} en total.`]);
});

$('#logs-delete-old').onclick = attempt(async () => {
  const days = Number($('#logs-days').value);
  if (!(days >= 1)) return toast('Escribe cuántos días: desde 1.');
  const limit = Date.now() / 1000 - days * 86400;
  const old = logsData.files.filter((f) => !f.in_use && f.modified <= limit);
  if (!old.length) return toast(`No hay logs de más de ${days} días que se puedan borrar.`);
  await deleteLogs({ older_than: days }, `¿Borrar los logs de más de ${days} días?`,
    [`Se borran ${old.length} ${old.length === 1 ? 'archivo' : 'archivos'}, ${size(old.reduce((n, f) => n + f.size, 0))} en total. El más reciente es del ${date(Math.max(...old.map((f) => f.modified)))}.`]);
});
$('#log-clear').onclick = resetLog;
$('#log-filter').oninput = refilterLog;

// ---------- Usuarios de Tomcat ----------

let usersFor = null, users = null;

const loadUsers = attempt(async () => {
  const id = current;
  usersFor = id;
  let data;
  try {
    data = await api(`/instances/${id}/users`);
  } catch (e) {
    if (id !== current) return;
    users = null;
    $('#user-add').disabled = true;
    $('#users-rows').replaceChildren(el('tr', {}, el('td', { colSpan: 3, className: 'form-error', textContent: e.message })));
    return;
  }
  if (id !== current) return;
  users = data;
  const l = data.list;
  const note = $('#users-note');
  note.hidden = l.writable && !l.unsupported;
  note.className = 'notice warn';
  if (!l.writable) note.textContent = 'El usuario con el que corre el panel no puede escribir conf/tomcat-users.xml.';
  else if (l.unsupported) note.textContent = `Este Tomcat guarda las claves con hash (${l.unsupported}) y el panel no sabe generarlas. Puedes cambiar roles; las claves se cambian en la pestaña Archivos.`;
  $('#users-hint').textContent = 'Usuarios de conf/tomcat-users.xml. Tomcat los vuelve a leer en unos segundos, sin reiniciar.'
    + (l.hashed && !l.unsupported ? ' Las claves se guardan con hash.' : '');
  $('#user-add').disabled = !l.writable || !!l.unsupported;
  $('#users-rows').replaceChildren(...(l.users.length ? l.users.map((u) => {
    const actions = el('td', { className: 'row-actions' });
    if (u.protected) actions.append(el('span', { className: 'muted', textContent: 'La usa el panel' }));
    else if (l.writable) actions.append(
      el('button', { textContent: 'Editar', onclick: () => openUser(u) }),
      el('button', { className: 'danger', textContent: 'Quitar', onclick: () => removeUser(u) }));
    return el('tr', {},
      el('td', {}, el('strong', { textContent: u.username })),
      el('td', {}, u.roles.length ? el('div', { className: 'chips' }, ...u.roles.map((r) => el('span', { className: 'chip', textContent: r, title: data.role_help[r] ?? '' })))
        : el('span', { className: 'muted', textContent: 'Sin roles' })),
      actions);
  }) : [el('tr', {}, el('td', { colSpan: 3, className: 'muted', textContent: 'No hay usuarios.' }))]));
});

const userForm = $('#user-form');
let userEditing = null;

function openUser(u) {
  userEditing = u;
  userForm.reset();
  userForm.querySelector('.form-error').textContent = '';
  userForm.querySelector('h3').textContent = u ? `Editar ${u.username}` : 'Agregar usuario';
  userForm.elements.username.value = u?.username ?? '';
  userForm.elements.password.required = !u;
  userForm.elements.password.placeholder = u ? 'Sin cambios' : '';
  $('#user-password-hint').textContent = u ? 'Déjala vacía para no cambiarla.' : 'Se guarda tal cual en conf/tomcat-users.xml.';
  const known = Object.keys(users.role_help);
  const all = users.list.roles;
  $('#user-roles').replaceChildren(...all.map((r) => el('label', {},
    el('input', { type: 'checkbox', value: r, checked: !!u?.roles.includes(r), onchange: checkMix }),
    r, el('small', { textContent: users.role_help[r] ?? (known.includes(r) ? '' : 'Rol de tus apps') }))));
  userForm.elements.extra.value = (u?.roles ?? []).filter((r) => !all.includes(r)).join(', ');
  checkMix();
  $('#user-dialog').showModal();
}
$('#user-add').onclick = () => openUser(null);

function chosenRoles() {
  const boxes = [...$('#user-roles').querySelectorAll('input:checked')].map((b) => b.value);
  const extra = userForm.elements.extra.value.split(',').map((r) => r.trim()).filter(Boolean);
  return [...new Set([...boxes, ...extra])];
}

function checkMix() {
  const r = chosenRoles();
  $('#user-mix').hidden = !(r.includes('manager-gui') && (r.includes('manager-script') || r.includes('manager-jmx')));
}
userForm.elements.extra.oninput = checkMix;

async function saveUser(body) {
  const r = await api(`/instances/${current}/users`, 'PUT', { ...body, version: users.list.version });
  await loadUsers();
  if (conf?.file.path === 'conf/tomcat-users.xml' && !dirty()) openConf(conf.file.path, false);
  toast(['Guardado.', ...r.warnings, r.running ? 'Tomcat lo toma en unos segundos.' : 'Se aplicará cuando inicies Tomcat.'].join(' '));
}

userForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = userForm.querySelector('.form-error'), button = userForm.querySelector('.primary');
  error.textContent = '';
  button.disabled = true;
  try {
    await saveUser({ original: userEditing?.username ?? '', username: userForm.elements.username.value, password: userForm.elements.password.value, roles: chosenRoles() });
    $('#user-dialog').close();
  } catch (err) {
    error.textContent = err.message;
  }
  button.disabled = false;
});

const removeUser = attempt(async (u) => {
  if (!(await ask(`¿Quitar el usuario ${u.username}?`, ['No podrá entrar a las apps ni al Manager con ese usuario. El archivo anterior queda en el historial de la pestaña Archivos.'], 'Quitar', 'danger solid'))) return;
  await saveUser({ original: u.username, username: u.username, remove: true });
});

// ---------- Puertos y memoria ----------

let settingsFor = null, settingsData = null;
const portsForm = $('#ports-form'), memoryForm = $('#memory-form');
const PORT_HELP = { Apagado: 'Solo escucha en este equipo. Sirve para detener Tomcat.', HTTP: 'El que abren los navegadores.', HTTPS: 'Con certificado.', AJP: 'Para un proxy como Apache httpd.' };

const recoveryForm = $('#recovery-form');
recoveryForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = recoveryForm.querySelector('.form-error');
  error.textContent = '';
  try {
    const f = recoveryForm.elements;
    await api(`/instances/${current}/settings/recovery`, 'PUT', { auto_restart: f.auto_restart.checked, start_with_panel: f.start_with_panel.checked });
    toast('Recuperación guardada.');
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

const cleanupForm = $('#cleanup-form');
function fillCleanup(d) {
  const c = d.cleanup, f = cleanupForm.elements;
  $('#cleanup-usage').textContent = `Ahora ocupan: logs ${size(c.logs)}, work ${size(c.work)} y temp ${size(c.temp)}.`;
  f.auto.checked = c.keep_days != null;
  f.days.value = c.keep_days ?? 30;
  f.days.disabled = !f.auto.checked;
  cleanupForm.querySelector('.form-error').textContent = '';
  $('#cleanup-dirs-error').textContent = '';
  const b = $('#cleanup-dirs');
  b.disabled = d.running || !(c.work + c.temp);
  b.title = d.running ? 'Detén Tomcat para vaciarlas.' : !(c.work + c.temp) ? 'Ya están vacías.' : '';
}
cleanupForm.elements.auto.onchange = () => { cleanupForm.elements.days.disabled = !cleanupForm.elements.auto.checked; };

cleanupForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const f = cleanupForm.elements, error = cleanupForm.querySelector('.form-error');
  error.textContent = '';
  const days = Number(f.days.value);
  if (f.auto.checked && !(days >= 1 && days <= 3650)) { error.textContent = 'Los días van entre 1 y 3650.'; return; }
  try {
    await api(`/instances/${current}/settings/logs`, 'PUT', { keep_days: f.auto.checked ? days : null });
    toast(f.auto.checked ? `Los logs de más de ${days} días se borrarán solos.` : 'Los logs ya no se borran solos.');
    loadSettings();
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

$('#cleanup-logs').onclick = () => openLogFiles();

$('#cleanup-dirs').onclick = async () => {
  const c = settingsData.cleanup, error = $('#cleanup-dirs-error');
  error.textContent = '';
  if (!(await ask('¿Vaciar work/ y temp/?', [`Se borra lo que hay dentro: ${size(c.work + c.temp)} en total. Las carpetas quedan, vacías.`,
    'Tomcat vuelve a compilar las JSP la primera vez que se pidan, así que esas páginas tardan un poco más al principio. Las sesiones guardadas en work/ se pierden.'], 'Vaciar', 'danger solid'))) return;
  try {
    const r = await api(`/instances/${current}/clean`, 'POST', { work: true, temp: true });
    toast(`Vacié work/ y temp/: ${r.files} ${r.files === 1 ? 'archivo' : 'archivos'}, ${size(r.bytes)}.`);
    if (r.failed.length) error.textContent = `No se pudieron borrar: ${r.failed.join('; ')}`;
    loadSettings();
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
};

const backupsForm = $('#backups-form');
let backupsData = null;
const loadBackups = attempt(async (id) => {
  const d = await api(`/instances/${id}/backups`);
  if (id !== current) return;
  backupsData = d;
  backupsForm.elements.keep.value = d.keep;
  backupsForm.querySelector('.form-error').textContent = '';
  const rows = d.apps.map((r) => el('tr', {}, el('td', { textContent: r.app }), el('td', { className: 'num', textContent: r.count }), el('td', { className: 'num', textContent: size(r.bytes) })));
  if (d.apps.length > 1) rows.push(el('tr', { className: 'total' }, el('td', { textContent: 'Total' }), el('td', { className: 'num', textContent: d.apps.reduce((n, r) => n + r.count, 0) }), el('td', { className: 'num', textContent: size(d.total) })));
  $('#backups-rows').replaceChildren(...(rows.length ? rows : [el('tr', {}, el('td', { colSpan: 3, className: 'muted', textContent: 'Todavía no hay respaldos.' }))]));
  backupsForm.querySelector('.primary').disabled = !can('admin');
  backupsForm.elements.keep.disabled = !can('admin');
});
backupsForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = backupsForm.querySelector('.form-error');
  error.textContent = '';
  const keep = Number(backupsForm.elements.keep.value);
  const extra = (backupsData?.apps ?? []).reduce((n, r) => n + Math.max(0, r.count - keep), 0);
  if (extra > 0 && !(await ask(`¿Guardar solo ${keep} por app?`, [`Se borran ahora ${extra} ${extra === 1 ? 'respaldo' : 'respaldos'}, los más viejos de cada app. No se podrá volver a esas versiones.`], 'Guardar y borrar', 'danger solid'))) return;
  try {
    const r = await api(`/instances/${current}/settings/backups`, 'PUT', { keep });
    toast(r.deleted ? `Se guardan ${keep} por app. Se borraron ${r.deleted} y se liberaron ${size(r.freed)}.` : `Se guardan ${keep} respaldos por app.`);
    await refresh();
    loadBackups(current);
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

const loadSettings = attempt(async () => {
  const id = current;
  settingsFor = id;
  const d = await api(`/instances/${id}/settings`);
  if (id !== current) return;
  settingsData = d;
  settingsData.home = selected()?.config.home;
  for (const f of [portsForm, memoryForm]) f.querySelector('.form-error').textContent = '';

  $('#ports-rows').replaceChildren(...d.ports.map((r) => {
    // El nombre no puede ser solo un número: form.elements['0'] devuelve el primer campo, no el que se llama 0.
    const input = el('input', { type: 'number', min: 1, max: 65535, name: `port-${r.key}`, value: r.port ?? '', disabled: r.fixed || !d.writable });
    let help = PORT_HELP[r.kind] ?? '';
    if (r.key === 'shutdown' && r.port == null && !r.fixed) { input.placeholder = 'Desactivado'; help = 'Desactivado: Tomcat solo se puede detener forzando el cierre. Escribe un puerto para activarlo.'; }
    if (r.fixed) help = 'Usa una variable: cámbialo en la pestaña Archivos.';
    else if (r.key === 'shutdown' && d.running) { input.disabled = true; help = 'Detén Tomcat para cambiarlo: encendido escucha en este puerto.'; }
    return el('label', { className: 'port-row' }, el('span', { textContent: r.kind }), input, el('small', { textContent: help }));
  }));
  portsForm.querySelector('.primary').disabled = !d.writable;

  fillGeneral();
  loadEnv(id);
  loadBackups(id);
  loadUpgrade(id);
  loadJavaHomes();
  recoveryForm.elements.auto_restart.checked = d.recovery.auto_restart;
  recoveryForm.elements.start_with_panel.checked = d.recovery.start_with_panel;
  recoveryForm.querySelector('.form-error').textContent = '';
  fillCleanup(d);
  const m = d.memory;
  memoryForm.elements.other.value = m.other ?? '';
  memoryForm.elements.xms.value = m.xms ?? '';
  memoryForm.elements.xmx.value = m.xmx ?? '';
  memoryForm.elements.xmx.max = memoryForm.elements.xms.max = m.total_mb || '';
  $('#memory-info').textContent = [
    m.total_mb && `Este servidor tiene ${human(m.total_mb)}.`,
    d.running && (m.running_xmx ? `Ahora corre con -Xmx${m.running_xmx}.` : 'Ahora corre con la memoria por defecto de Java.'),
    'Se aplica al iniciar Tomcat desde el panel.',
  ].filter(Boolean).join(' ');
  const warn = m.service ? 'Este Tomcat corre como servicio: su memoria se configura en el servicio, no aquí.'
    : m.setenv ? 'bin/setenv también define -Xms o -Xmx. Si lo hace sin incluir $CATALINA_OPTS, su valor reemplaza al de aquí: revísalo en la pestaña Archivos.' : '';
  $('#memory-warn').textContent = warn;
  $('#memory-warn').hidden = !warn;
  for (const e of memoryForm.elements) e.disabled = m.service;
  $('#memory-presets').replaceChildren(...[512, 1024, 2048, 4096, 8192].filter((v) => !m.total_mb || v <= m.total_mb * 0.75).map((v) =>
    el('button', { type: 'button', textContent: `Máx. ${human(v)}`, disabled: m.service, onclick: () => { memoryForm.elements.xmx.value = v; } })));
});

function human(mb) { return mb >= 1024 ? `${+(mb / 1024).toFixed(1)} GB` : `${mb} MB`; }

function settingsSaved(r, what) {
  const note = $('#settings-note');
  note.className = `notice ${r.warnings?.length ? 'warn' : 'ok'}`;
  note.replaceChildren(el('span', { textContent: [what, ...(r.warnings ?? []), r.running ? 'Reinicia Tomcat para aplicarlos.' : 'Se aplicarán cuando inicies Tomcat.'].join(' ') }));
  if (r.running) note.append(el('button', { className: 'warning', textContent: 'Reiniciar ahora', onclick: () => act('restart') }));
  note.hidden = false;
}

portsForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = portsForm.querySelector('.form-error');
  error.textContent = '';
  const ports = {};
  for (const r of settingsData.ports) {
    const input = portsForm.elements[`port-${r.key}`];
    if (r.fixed || !input) continue;
    if (input.value === '') { if (r.key === 'shutdown' && r.port == null) ports.shutdown = -1; continue; }
    ports[r.key] = +input.value;
  }
  try {
    const r = await api(`/instances/${current}/settings/ports`, 'PUT', { ports, version: settingsData.version });
    await loadSettings();
    await refresh();
    if (conf?.file.path === 'conf/server.xml' && !dirty()) openConf(conf.file.path, false);
    settingsSaved(r, 'Puertos guardados.');
  } catch (err) {
    error.textContent = err.message;
  }
});

memoryForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = memoryForm.querySelector('.form-error');
  error.textContent = '';
  const num = (v) => (v === '' ? null : +v);
  try {
    const r = await api(`/instances/${current}/settings/memory`, 'PUT', { xms: num(memoryForm.elements.xms.value), xmx: num(memoryForm.elements.xmx.value), other: memoryForm.elements.other.value });
    await loadSettings();
    await refresh();
    settingsSaved(r, 'Opciones de Java guardadas.');
  } catch (err) {
    error.textContent = err.message;
  }
});

// ---------- Cambiar de versión de Tomcat ----------

const upgradeForm = $('#upgrade-form');

const loadUpgrade = attempt(async (id) => {
  const d = await api(`/instances/${id}/upgrade`);
  if (id !== current) return;
  upgradeForm.querySelector('.form-error').textContent = '';
  $('#upgrade-info').textContent = d.current ? `Ahora usa Tomcat ${d.current}.` : '';
  const pick = upgradeForm.elements.version;
  pick.replaceChildren(...d.candidates.map((v) => el('option', { value: v.version, textContent: `Tomcat ${v.version} (Java ${v.java ?? '?'} o superior)` })));
  const note = d.blocker || (!d.candidates.length ? 'No hay otra versión descargada. Descarga una en Configuración → Versiones de Tomcat.' : '');
  $('#upgrade-note').textContent = note;
  $('#upgrade-note').hidden = !note;
  pick.disabled = upgradeForm.querySelector('.primary').disabled = Boolean(note);
});

// Lo que el cambio va a hacer, en frases cortas para el diálogo de confirmación.
function upgradeLines(d) {
  const p = d.plan, lines = [];
  const list = (title, items) => el('div', {}, el('p', { textContent: title }), el('ul', {}, ...items.map((t) => el('li', { textContent: t }))));
  if (d.running) lines.push(el('p', { className: 'notice warn', textContent: 'Tomcat está encendido: detenlo antes de cambiar de versión.' }));
  if (!d.java.ok) lines.push(el('p', { className: 'notice warn', textContent: d.java.found
    ? `Tomcat ${p.to} necesita Java ${d.java.needed} o superior, y esta instancia usa la ${d.java.found}. Cambia JAVA_HOME en General primero.`
    : 'No encontré la Java de esta instancia. Revisa JAVA_HOME en General.' }));
  if (p.namespace_change) lines.push(el('p', { className: 'notice warn', textContent: p.to.split('.')[0] >= 10
    ? 'Tomcat 10 en adelante usa jakarta.servlet en lugar de javax.servlet: las apps hechas para Tomcat 9 no funcionan sin migrarlas.'
    : 'Tomcat 9 usa javax.servlet: las apps hechas para Tomcat 10 o superior (jakarta.servlet) no funcionan en él.' }));
  if (p.apps.length) lines.push(list('Apps que probablemente no funcionen:', p.apps));
  if (p.conf.replace.length || p.conf.add.length) lines.push(list('Pasan a los de la versión nueva, porque nadie los cambió:', [...p.conf.replace, ...p.conf.add].map((f) => `conf/${f}`)));
  if (p.conf.keep.length) lines.push(list('Se quedan como están, porque tienen cambios tuyos:', p.conf.keep.map((f) => `conf/${f}`)));
  if (p.important_kept.length) lines.push(el('p', { className: 'hint', textContent: `Al cambiar de rama, compara ${p.important_kept.map((f) => `conf/${f}`).join(', ')} con los de Tomcat ${p.to}: puede haber opciones nuevas o que ya no existen.` }));
  for (const b of p.bundled) {
    lines.push(el('p', { textContent: b.action === 'replace'
      ? `La app ${b.name} se cambia por la de Tomcat ${p.to}${b.keeps_context ? ', conservando tu META-INF/context.xml' : ''}.`
      : `La app ${b.name} no es la que trae Tomcat: se queda como está y puede no funcionar con la versión nueva.` }));
  }
  lines.push(el('p', { className: 'hint', textContent: 'Antes se respalda conf/ dentro de la instancia, en .panel-upgrade. Se vacía work/, y al terminar el panel comprueba la configuración con la versión nueva. Para volver, cambia otra vez a la versión anterior.' }));
  return lines;
}

upgradeForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = upgradeForm.querySelector('.form-error'), id = current, version = upgradeForm.elements.version.value;
  error.textContent = '';
  try {
    const d = await api(`/instances/${id}/upgrade?version=${encodeURIComponent(version)}`);
    if (d.blocker) { error.textContent = d.blocker; return; }
    const blocked = d.running || !d.java.ok;
    const name = selected().config.name;
    if (blocked) { await ask(`No se puede cambiar ${name} a Tomcat ${version} todavía`, upgradeLines(d), 'Entendido'); return; }
    if (!(await ask(`¿Cambiar ${name} de Tomcat ${d.current} a ${version}?`, upgradeLines(d), `Cambiar a Tomcat ${version}`, 'warning solid'))) return;
    await api(`/instances/${id}/upgrade`, 'POST', { version });
    settingsFor = null;
    await refresh();
  } catch (err) {
    if (!err.cancelled) error.textContent = err.message;
  }
});

// ---------- Variables de entorno ----------

const envForm = $('#env-form');
let envData = null;

const loadEnv = attempt(async (id) => {
  const d = await api(`/instances/${id}/env`);
  if (id !== current) return;
  envData = d;
  envForm.querySelector('.form-error').textContent = '';
  $('#env-rows').replaceChildren();
  d.vars.forEach(addEnvRow);
  if (!d.vars.length) addEnvRow();
  envForm.querySelectorAll('input, button').forEach((b) => { b.disabled = d.service; });
  const warn = [];
  if (d.service) warn.push('Este Tomcat corre como servicio: sus variables de entorno se configuran en el servicio, no en el panel.');
  if (d.overridden.length) warn.push(`bin/setenv también define ${d.overridden.join(', ')}: al iniciar, gana el valor de setenv.`);
  $('#env-warn').hidden = !warn.length;
  $('#env-warn').textContent = warn.join(' ');
});

function addEnvRow(v = {}) {
  const saved = v.secret && v.name;  // un secreto guardado: su valor no está en el navegador
  const name = el('input', { type: 'text', value: v.name ?? '', placeholder: 'NOMBRE', spellcheck: false, ariaLabel: 'Nombre', autocomplete: 'off' });
  const value = el('input', { type: v.secret ? 'password' : 'text', value: v.value ?? '', spellcheck: false, ariaLabel: 'Valor', autocomplete: 'new-password',
    placeholder: saved ? 'Guardado: escribe para cambiarlo' : 'valor' });
  const secret = el('input', { type: 'checkbox', checked: !!v.secret });
  secret.onchange = () => {
    value.type = secret.checked ? 'password' : 'text';
    // Para dejar de ser secreto hay que escribir el valor: si no, se revelaría.
    value.placeholder = saved && !secret.checked ? 'Escribe el valor otra vez' : saved ? 'Guardado: escribe para cambiarlo' : 'valor';
  };
  const remove = el('button', { type: 'button', className: 'link', textContent: 'Quitar', ariaLabel: `Quitar ${v.name ?? 'variable'}` });
  const row = el('div', { className: 'env-row' }, name, value, el('label', { className: 'check' }, secret, ' Secreta'), remove);
  row.original = v.name ?? null;
  row.saved = !!saved;
  remove.onclick = () => { row.remove(); if (!$('#env-rows').children.length) addEnvRow(); };
  $('#env-rows').append(row);
  return row;
}

$('#env-add').onclick = () => addEnvRow().querySelector('input').focus();

// Pegar un bloque NOMBRE=valor, como un archivo .env.
$('#env-import').onclick = attempt(async () => {
  const area = el('textarea', { rows: 8, spellcheck: false, placeholder: 'DB_URL=jdbc:postgresql://localhost/tienda\nDB_USER=tienda', className: 'mono' });
  const asSecret = el('input', { type: 'checkbox' });
  if (!(await ask('Pegar variables', [
    'Una por línea, como NOMBRE=valor. Las líneas vacías y las que empiezan con # se ignoran. Si una ya existe, se reemplaza su valor.',
    area, el('label', { className: 'check' }, asSecret, ' Marcarlas como secretas'),
  ], 'Agregar'))) return;
  const rows = [...$('#env-rows').children];
  let added = 0;
  for (const line of area.value.split(/\r?\n/)) {
    const t = line.trim().replace(/^export\s+/, '');
    if (!t || t.startsWith('#') || !t.includes('=')) continue;
    const k = t.slice(0, t.indexOf('=')).trim();
    let v = t.slice(t.indexOf('=') + 1).trim();
    if (/^(['"]).*\1$/.test(v)) v = v.slice(1, -1);
    let row = rows.find((r) => r.querySelector('input').value.trim() === k)
      ?? rows.find((r) => !r.querySelector('input').value.trim() && !r.saved);
    if (!row) { row = addEnvRow(); rows.push(row); }
    const [name, value, secret] = row.querySelectorAll('input');
    name.value = k; value.value = v;
    if (asSecret.checked && !secret.checked) { secret.checked = true; secret.onchange(); }
    added++;
  }
  toast(added ? `${added} ${added === 1 ? 'variable agregada' : 'variables agregadas'}. Revisa y guarda.` : 'No encontré líneas NOMBRE=valor.');
});

envForm.addEventListener('submit', async (e) => {
  e.preventDefault();
  const error = envForm.querySelector('.form-error');
  error.textContent = '';
  const vars = [...$('#env-rows').children].map((row) => {
    const [name, value, secret] = row.querySelectorAll('input');
    return { name: name.value, original: row.original, value: value.value, secret: secret.checked };
  });
  try {
    const r = await api(`/instances/${current}/env`, 'PUT', { vars });
    await loadEnv(current);
    if (!r.changed) { toast('No había cambios.'); return; }
    settingsSaved(r, 'Variables de entorno guardadas.');
    toast(r.running ? 'Variables guardadas. Reinicia Tomcat para aplicarlas.' : 'Variables guardadas.');
  } catch (err) {
    error.textContent = err.message;
  }
});

const generalForm = $('#general-form'), managerForm = $('#manager-form');

// Rellena General, Acceso al Manager y Quitar con los datos de la instancia abierta.
function fillGeneral() {
  const i = selected();
  if (!i) return;
  const c = i.config;
  for (const f of ['name', 'home', 'base', 'java_home', 'service']) generalForm.elements[f].value = c[f] ?? '';
  // Las carpetas de una instancia creada por el panel no se cambian a mano.
  $('#general-folders').hidden = i.owned;
  $('#general-facts').textContent = [
    i.version && `Tomcat ${i.version}`,
    i.owned ? `creada por el panel en ${c.base}` : null,
  ].filter(Boolean).join(', ');
  const lock = i.running;
  for (const f of ['home', 'base', 'service']) generalForm.elements[f].disabled = lock;
  $('#general-lock').hidden = !lock;
  generalForm.querySelector('.form-error').textContent = '';

  managerForm.elements.manager_user.value = c.manager_user ?? '';
  managerForm.elements.manager_password.value = '';
  managerForm.elements.manager_password.placeholder = i.manager_password_set ? 'Sin cambios' : '';
  $('#manager-state').textContent = c.manager_user ? `El panel entra como ${c.manager_user}.` : 'El panel no tiene acceso: no se ven las sesiones.';
  managerForm.querySelector('.form-error').textContent = '';

  $('#remove').disabled = i.running;
  $('#remove-info').textContent = i.running ? 'Detén Tomcat antes de quitarla: si no, seguiría encendido sin que el panel lo vea.'
    : i.owned ? 'La quita del panel. Podrás borrar también su carpeta, o recuperarla después.'
    : 'La quita del panel. Tomcat y sus archivos no se tocan: podrás registrarlo otra vez.';
}

// Guarda la instancia con los campos cambiados; lo demás queda como está.
async function saveInstance(form, fields) {
  const i = selected(), error = form.querySelector('.form-error');
  error.textContent = '';
  const body = { ...i.config, manager_password: '' };
  for (const f of fields) if (!form.elements[f].disabled) body[f] = form.elements[f].value;
  try {
    await api(`/instances/${i.id}`, 'PUT', body);
    await refresh();
    fillGeneral();
    toast('Guardado.');
  } catch (err) {
    error.textContent = err.message;
  }
}
generalForm.addEventListener('submit', (e) => { e.preventDefault(); saveInstance(generalForm, ['name', 'home', 'base', 'java_home', 'service']); });
managerForm.addEventListener('submit', (e) => { e.preventDefault(); saveInstance(managerForm, ['manager_user', 'manager_password']); });

// ---------- Archivos de configuración ----------

const text = $('#conf-text'), gutter = $('#conf-lines');
let confFor = null;    // instancia cuya lista de archivos se muestra
let conf = null;       // archivo abierto: { file, backups, effect, original }
let confEditing = false; // el visor pasa a editor solo con el botón Editar

// Lo común tiene su formulario: se indica al abrir el archivo.
const FORM_FOR = {
  'conf/tomcat-users.xml': ['Para agregar o cambiar usuarios usa la pestaña Usuarios.', 'users', 'Ir a Usuarios'],
  'conf/server.xml': ['Para cambiar puertos usa la pestaña Ajustes.', 'settings', 'Ir a Ajustes'],
  'bin/setenv.sh': ['Para la memoria y las opciones de Java usa la pestaña Ajustes.', 'settings', 'Ir a Ajustes'],
  'bin/setenv.bat': ['Para la memoria y las opciones de Java usa la pestaña Ajustes.', 'settings', 'Ir a Ajustes'],
};

const dirty = () => !!conf && text.value !== conf.original;

// Pregunta antes de perder cambios sin guardar. Devuelve true si se puede seguir.
async function leaveConf() {
  if (!dirty()) return true;
  return ask(`¿Descartar los cambios en ${conf.file.path}?`, ['Todavía no los guardaste.'], 'Descartar', 'danger solid');
}
window.addEventListener('beforeunload', (e) => { if (dirty()) e.preventDefault(); });

function resetConf() {
  confFor = null;
  conf = null;
  $('#conf-files').replaceChildren();
  showFile(null);
}

const loadConfFiles = attempt(async () => {
  const id = current;
  confFor = id;
  const { files } = await api(`/instances/${id}/conf`);
  if (id !== current) return;
  confFiles = files;
  const groups = [
    ['Tomcat', files.filter((f) => /^conf\/[^/]+$/.test(f.path) && !f.own)],
    ['Tus archivos', files.filter((f) => f.own)],
    ['Contextos de apps', files.filter((f) => /^conf\/.+\/.+\/.+$/.test(f.path))],
    ['Arranque', files.filter((f) => f.path.startsWith('bin/'))],
  ];
  const nodes = [];
  for (const [title, list] of groups) {
    if (!list.length) continue;
    nodes.push(el('h4', { textContent: title }));
    for (const f of list) {
      const parts = f.path.split('/');
      const b = el('button', { className: 'item', title: f.path },
        el('span', { className: 'item-text' },
          el('span', { textContent: parts.at(-1) }),
          parts.length > 3 ? el('small', { textContent: parts.slice(1, -1).join('/') })
            : !f.exists ? el('small', { textContent: 'No existe todavía' }) : null));
      b.dataset.path = f.path;
      b.onclick = () => openConf(f.path);
      nodes.push(b);
    }
  }
  $('#conf-files').replaceChildren(...nodes);
  const keep = conf && files.some((f) => f.path === conf.file.path) ? conf.file.path : null;
  if (keep) markFile(); else openConf(files.find((f) => f.path === 'conf/server.xml')?.path ?? files[0]?.path, false);
});

let confFiles = [];
const isOwn = (path) => confFiles.some((f) => f.path === path && f.own);
const confDir = () => { const c = selected()?.config; return `${(c?.base || c?.home || '').replace(/[\\/]+$/, '')}/conf/`; };

$('#conf-new').onclick = attempt(async () => {
  if (!(await leaveConf())) return;
  const name = el('input', { placeholder: 'miapp.properties', spellcheck: false, autocomplete: 'off', className: 'mono' });
  if (!(await ask('Nuevo archivo en conf/', [
    `Se crea en ${confDir()}. Sirve para la configuración que lee tu app, como un .properties.`,
    'Si la app no lo encuentra, revisa en el error qué ruta busca: tiene que ser esta carpeta.',
    el('label', {}, 'Nombre', name),
  ], 'Crear'))) return;
  const r = await api(`/instances/${current}/conf/new?name=${encodeURIComponent(name.value.trim())}`, 'PUT');
  toast(`${r.path} creado. Escribe su contenido y guarda.`);
  await loadConfFiles();
  await openConf(r.path, false);
  confEditing = true;
  text.readOnly = false;
  updateConf();
  text.focus();
});

// Sube un archivo de tu equipo: si no existe, tal cual; si existe, se carga en el editor
// para revisar las diferencias antes de guardar.
$('#conf-upload-btn').onclick = async () => { if (await leaveConf()) { $('#conf-upload').value = ''; $('#conf-upload').click(); } };
$('#conf-upload').onchange = attempt(async () => {
  const file = $('#conf-upload').files[0];
  if (!file) return;
  if (file.size > 2 * 1024 * 1024) throw new Error('El archivo es demasiado grande: el máximo es 2 MB.');
  const bytes = new Uint8Array(await file.arrayBuffer());
  const path = `conf/${file.name}`;
  if (confFiles.some((f) => f.path === path && f.exists)) {
    let content;
    try { content = new TextDecoder('utf-8', { fatal: true }).decode(bytes); } catch { content = new TextDecoder('windows-1252').decode(bytes); }
    if (!(await ask(`${path} ya existe`, [
      'Se carga lo que subiste en el editor, en lugar del contenido actual. Revisa las diferencias y guarda si está bien.',
      'Se conserva la codificación del archivo actual, y la versión actual queda en el historial.',
    ], 'Cargar en el editor'))) return;
    await openConf(path, false);
    confEditing = true;
    text.readOnly = !conf.file.writable;
    text.value = content.replace(/\r\n/g, '\n');
    updateConf();
    return;
  }
  const r = await fetch(`/api/instances/${current}/conf/new?name=${encodeURIComponent(file.name)}`, {
    method: 'PUT', headers: { 'x-panel': '1', 'content-type': 'application/octet-stream' }, body: bytes,
  });
  const d = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(d.error ?? `HTTP ${r.status}`);
  toast(`${d.path} subido. ${d.effect}`);
  await loadConfFiles();
  await openConf(d.path, false);
});

$('#conf-delete').onclick = attempt(async () => {
  const path = conf.file.path;
  if (!(await ask(`¿Borrar ${path}?`, [
    'Queda una copia en su historial: puedes recuperarla creando el archivo otra vez con el mismo nombre.',
    'Si una app lo usa, dejará de encontrarlo la próxima vez que lo lea.',
  ], 'Borrar', 'danger solid'))) return;
  await api(`/instances/${current}/conf/file?path=${encodeURIComponent(path)}&version=${conf.file.version}`, 'DELETE');
  toast(`${path} borrado.`);
  conf = null;
  await loadConfFiles();
});

function markFile() {
  for (const b of $('#conf-files').querySelectorAll('.item')) {
    const on = conf?.file.path === b.dataset.path;
    if (on) b.setAttribute('aria-current', 'true'); else b.removeAttribute('aria-current');
    b.classList.toggle('changed', on && dirty());
  }
}

function showFile(data) {
  if (data?.file.path !== conf?.file.path) confEditing = false;
  conf = data;
  const f = data?.file;
  text.value = f?.text ?? '';
  text.disabled = !f;
  text.readOnly = !confEditing || (!!f && !f.writable);
  const hint = $('#conf-hint'), form = f && FORM_FOR[f.path];
  hint.hidden = !form;
  if (form) hint.replaceChildren(el('span', { textContent: form[0] }), el('button', { className: 'link', textContent: form[2], onclick: () => showTab(form[1]) }));
  text.scrollTop = 0;
  $('#conf-name').textContent = f?.path ?? 'Elige un archivo';
  $('#conf-meta').textContent = !f ? '' : [
    f.exists ? f.encoding : 'No existe: se creará al guardar',
    f.exists && (f.crlf ? 'fin de línea CRLF' : 'fin de línea LF'),
    !f.writable && 'solo lectura',
  ].filter(Boolean).join(' · ');
  const note = $('#conf-note');
  note.hidden = !f || f.writable;
  note.className = 'notice warn';
  note.textContent = f && !f.writable ? 'El usuario con el que corre el panel no puede escribir este archivo. Puedes verlo, pero no guardarlo.' : '';
  $('#conf-history').disabled = !data?.backups.length;
  updateConf();
  if (!f) closeFind();
  else if (!$('#conf-find').hidden) runFind(true);
}

// ---------- Colores del editor ----------
// Un resaltador pequeño por tipo de archivo, sin bibliotecas: el panel funciona sin internet.
const escHtml = (s) => s.replace(/[&<>]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' })[c]);
const tok = (cls, s) => (s ? `<span class="t-${cls}">${escHtml(s)}</span>` : '');

// Recorre el texto con una lista de reglas [expresión, clase o función]; lo demás queda sin color.
function lex(src, rules, flags = 'gm') {
  const re = new RegExp(rules.map(([r]) => `(${r})`).join('|'), flags);
  let out = '', last = 0;
  for (const m of src.matchAll(re)) {
    if (!m[0]) continue;
    out += escHtml(src.slice(last, m.index));
    const kind = rules[m.slice(1).findIndex((g) => g !== undefined)][1];
    out += typeof kind === 'function' ? kind(m[0]) : tok(kind, m[0]);
    last = m.index + m[0].length;
  }
  return out + escHtml(src.slice(last));
}
const END = '(?![\\s\\S])'; // fin del texto, para un comentario sin cerrar mientras se escribe
const DOLLAR = '\\$\\{[^}\\n]*\\}';
const strWith = (vars) => (s) => `<span class="t-str">${lex(s, [[vars, 'var']])}</span>`;
const xmlTag = (t) => lex(t, [['</?[\\w:.-]+', 'tag'], ['[\\w:.-]+(?=\\s*=)', 'attr'], ['"[^"]*"|\'[^\']*\'', strWith(DOLLAR)], ['/?>', 'tag']]);

// .properties va por líneas: una línea que termina en \ sigue en la siguiente.
function properties(src) {
  let more = false;
  const value = (v) => lex(v, [[DOLLAR, 'var']]);
  const continues = (line) => /(?:^|[^\\])(?:\\\\)*\\$/.test(line);
  return src.split('\n').map((line) => {
    if (more) { more = continues(line); return value(line); }
    if (/^\s*[#!]/.test(line)) return tok('com', line);
    const m = line.match(/^(\s*)((?:\\.|[^\s=:\\])+)(\s*[=:]?\s*)(.*)$/);
    if (!m) return escHtml(line);
    more = continues(line);
    return escHtml(m[1]) + tok('key', m[2]) + escHtml(m[3]) + value(m[4]);
  }).join('\n');
}

const SYNTAX = {
  xml: (s) => lex(s, [
    [`<!--[\\s\\S]*?(?:-->|${END})`, 'com'],
    [`<!\\[CDATA\\[[\\s\\S]*?(?:\\]\\]>|${END})`, 'str'],
    ['<[?!][^>]*>', 'meta'],
    ['</?[\\w:.-]+(?:[^<>"\']|"[^"]*"|\'[^\']*\')*>', xmlTag],
    ['&[\\w#]+;', 'ent'],
  ]),
  properties,
  sh: (s) => lex(s, [
    ['(?:^|(?<=\\s))#.*', 'com'],
    ['"(?:\\\\.|[^"\\\\])*"', strWith(`${DOLLAR}|\\$\\w+`)],
    ["'[^']*'", 'str'],
    [`${DOLLAR}|\\$\\w+`, 'var'],
    ['\\b(?:export|if|then|else|elif|fi|for|do|done|case|esac|in|while|unset|local)\\b', 'kw'],
    ['\\b[A-Za-z_]\\w*(?==)', 'key'],
  ]),
  bat: (s) => lex(s, [
    ['^\\s*(?:@?rem\\b|::).*', 'com'],
    ['"[^"\\n]*"', strWith('%[\\w~]+%?|![\\w]+!')],
    ['%~?[\\w]+%?|![\\w]+!', 'var'],
    ['\\b(?:set|setlocal|endlocal|if|else|not|exist|defined|goto|call|exit|echo|equ|neq)\\b', 'kw'],
    ['(?<=\\bset\\s+"?)[\\w.]+(?==)', 'key'],
  ], 'gmi'),
  policy: (s) => lex(s, [
    [`//.*|/\\*[\\s\\S]*?(?:\\*/|${END})`, 'com'],
    ['"(?:\\\\.|[^"\\\\])*"', strWith(DOLLAR)],
    ['\\b(?:grant|permission|codeBase|signedBy|principal|keystore)\\b', 'kw'],
    ['\\b[\\w.]+Permission\\b', 'tag'],
  ]),
};
// Lo que se edita en las apps: JavaScript, Java, CSS y páginas (HTML y JSP).
const JS_KW = 'const|let|var|function|return|if|else|for|while|do|switch|case|break|continue|new|this|class|extends|import|export|from|default|try|catch|finally|throw|typeof|instanceof|in|of|async|await|null|undefined|true|false|yield|delete|void|super|static';
const JAVA_KW = 'abstract|assert|boolean|break|byte|case|catch|char|class|const|continue|default|do|double|else|enum|extends|final|finally|float|for|if|implements|import|instanceof|int|interface|long|native|new|package|private|protected|public|return|short|static|super|switch|synchronized|this|throw|throws|transient|try|var|void|volatile|while|true|false|null|record';
const C_COMMENT = `//.*|/\\*[\\s\\S]*?(?:\\*/|${END})`;
const QUOTED = '"(?:\\\\.|[^"\\\\\\n])*"?|\'(?:\\\\.|[^\'\\\\\\n])*\'?';
const NUMBER = '\\b(?:0[xX][\\da-fA-F]+|\\d+(?:\\.\\d+)?)[lLfFdD]?\\b';
const js = (s) => lex(s, [
  [C_COMMENT, 'com'],
  ['`(?:\\\\[\\s\\S]|[^`\\\\])*`?', strWith('\\$\\{[^}\\n]*\\}')],
  [QUOTED, 'str'],
  [`\\b(?:${JS_KW})\\b`, 'kw'],
  [NUMBER, 'num'],
]);
const java = (s) => lex(s, [
  [C_COMMENT, 'com'],
  [QUOTED, 'str'],
  ['@\\w+', 'meta'],
  [`\\b(?:${JAVA_KW})\\b`, 'kw'],
  [NUMBER, 'num'],
]);
const css = (s) => lex(s, [
  [`/\\*[\\s\\S]*?(?:\\*/|${END})`, 'com'],
  [QUOTED, 'str'],
  ['@[\\w-]+', 'kw'],
  ['[\\w-]+(?=\\s*:[^;{}]*[;}])', 'attr'],
  ['[^\\s{};,][^{};]*?(?=\\s*\\{)', 'tag'],
  ['#[\\da-fA-F]{3,8}\\b|-?\\b\\d+(?:\\.\\d+)?(?:px|em|rem|vh|vw|ms|s|deg|fr|%)?', 'num'],
]);
// <% … %> de una JSP: el código de adentro es Java.
const scriptlet = (t) => {
  const open = t.match(/^<%[=!@]?/)[0], close = t.endsWith('%>') ? '%>' : '';
  return tok('meta', open) + java(t.slice(open.length, t.length - close.length)) + tok('meta', close);
};
// <script> y <style> dentro de una página: la etiqueta como etiqueta y el contenido en su lenguaje.
const embedded = (name, paint) => (t) => {
  const open = t.match(/^<[^>]*>/)[0], close = t.match(new RegExp(`</${name}>$`, 'i'))?.[0] ?? '';
  return xmlTag(open) + paint(t.slice(open.length, t.length - close.length)) + (close ? xmlTag(close) : '');
};
const page = (s) => lex(s, [
  [`<%--[\\s\\S]*?(?:--%>|${END})`, 'com'],
  [`<!--[\\s\\S]*?(?:-->|${END})`, 'com'],
  [`<%[\\s\\S]*?(?:%>|${END})`, scriptlet],
  [`<script\\b[^>]*>[\\s\\S]*?(?:</script>|${END})`, embedded('script', js)],
  [`<style\\b[^>]*>[\\s\\S]*?(?:</style>|${END})`, embedded('style', css)],
  ['<[?!][^>]*>', 'meta'],
  ['</?[\\w:.-]+(?:[^<>"\']|"[^"]*"|\'[^\']*\')*>', xmlTag],
  [`${DOLLAR}|#\\{[^}\\n]*\\}`, 'var'],
  ['&[\\w#]+;', 'ent'],
], 'gmi');
// JSON: las claves (un texto seguido de dos puntos) se distinguen de los valores.
const json = (s) => lex(s, [
  ['"(?:\\\\.|[^"\\\\\\n])*"(?=\\s*:)', 'key'],
  ['"(?:\\\\.|[^"\\\\\\n])*"?', 'str'],
  ['\\b(?:true|false|null)\\b', 'kw'],
  ['-?\\b\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?\\b', 'num'],
]);
Object.assign(SYNTAX, { js, java, css, page, json });
// .jrxml (y .jxml) son los reportes de JasperReports, en XML.
const SYNTAX_ALIAS = { xsd: 'xml', tld: 'xml', wsdl: 'xml', jrxml: 'xml', jxml: 'xml', xsl: 'xml', xslt: 'xml', mjs: 'js', jsp: 'page', jspf: 'page', jspx: 'page', tag: 'page', html: 'page', htm: 'page', xhtml: 'page', vm: 'page', ftl: 'page' };
function syntaxOf(path = '') {
  const ext = path.split('.').pop().toLowerCase();
  return SYNTAX_ALIAS[ext] ?? (SYNTAX[ext] ? ext : null);
}

const hl = $('#conf-hl');
let paintQueued = false;
function paintConf() {
  if (paintQueued) return;
  paintQueued = true;
  requestAnimationFrame(() => {
    paintQueued = false;
    const src = text.value, kind = syntaxOf(conf?.file.path);
    // Un archivo muy grande se muestra sin colores, para que escribir siga siendo fluido.
    hl.innerHTML = (kind && src.length < 300_000 ? SYNTAX[kind](src) : escHtml(src)) + '\n';
    hl.scrollTop = text.scrollTop;
    hl.scrollLeft = text.scrollLeft;
  });
}

function updateConf() {
  paintConf();
  const n = text.value.split('\n').length;
  if (gutter.dataset.n != n) {
    gutter.dataset.n = n;
    gutter.textContent = Array.from({ length: n }, (_, i) => i + 1).join('\n');
  }
  gutter.scrollTop = text.scrollTop;
  const changed = dirty();
  $('#conf-save').disabled = !changed || !conf?.file.writable;
  $('#conf-discard').disabled = !changed;
  $('#conf-edit').hidden = confEditing;
  $('#conf-delete').hidden = !conf || !conf.file.exists || !isOwn(conf.file.path) || dirty();
  $('#conf-edit').disabled = !conf || !conf.file.writable;
  $('#conf-save').hidden = $('#conf-discard').hidden = !confEditing;
  $('#conf-find-open').disabled = !conf;
  $('#find-replace').hidden = !confEditing || !conf?.file.writable;
  markFile();
}
text.addEventListener('input', () => {
  if (conf?.file.writable) $('#conf-note').hidden = true; // el aviso de guardado ya no aplica
  updateConf();
  if (!$('#conf-find').hidden) runFind(false);
});
text.addEventListener('scroll', () => {
  gutter.scrollTop = hl.scrollTop = marks.scrollTop = text.scrollTop;
  hl.scrollLeft = marks.scrollLeft = text.scrollLeft;
});

// Tab sangra; Escape seguido de Tab sale del editor con el teclado.
let escaped = false;
text.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { escaped = true; return; }
  if (e.key === 'Tab' && !escaped && !e.shiftKey && !text.readOnly) {
    e.preventDefault();
    document.execCommand('insertText', false, '  ');
  }
  escaped = false;
});

// ---------- Buscar y reemplazar en el editor ----------
// Las coincidencias se pintan en una capa detrás de los colores, alineada con el texto.
const marks = $('#conf-marks'), findInput = $('#find-text');
const MAX_MATCHES = 10_000;
let found = [], foundAt = -1;

function findRegex() {
  const q = findInput.value;
  if (!q) return null;
  return new RegExp(q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), $('#find-case').checked ? 'g' : 'gi');
}

// Busca de nuevo. Con jump, salta a la primera coincidencia desde el cursor.
function runFind(jump) {
  const re = findRegex(), src = text.value;
  found = [];
  if (re) for (const m of src.matchAll(re)) { found.push(m.index); if (found.length >= MAX_MATCHES) break; }
  const len = findInput.value.length;
  if (!found.length) foundAt = -1;
  else if (jump || foundAt < 0) {
    const from = text.selectionStart ?? 0;
    foundAt = Math.max(0, found.findIndex((i) => i >= from));
  } else foundAt = Math.min(foundAt, found.length - 1);
  paintMarks(len);
  const count = $('#find-count');
  count.textContent = !findInput.value ? '' : found.length ? `${foundAt + 1} de ${found.length}${found.length >= MAX_MATCHES ? '+' : ''}` : 'Sin resultados';
  count.classList.toggle('none', !!findInput.value && !found.length);
  for (const id of ['#find-prev', '#find-next', '#replace-one', '#replace-all']) $(id).disabled = !found.length;
  if (jump && found.length) revealMatch();
}

function paintMarks(len) {
  if (!found.length) { marks.textContent = ''; return; }
  const src = text.value;
  let out = '', last = 0;
  found.forEach((at, n) => {
    out += escHtml(src.slice(last, at)) + `<mark${n === foundAt ? ' class="cur"' : ''}>${escHtml(src.slice(at, at + len))}</mark>`;
    last = at + len;
  });
  marks.innerHTML = out + escHtml(src.slice(last)) + '\n';
  marks.scrollTop = text.scrollTop;
  marks.scrollLeft = text.scrollLeft;
}

// Desplaza el editor hasta la coincidencia actual y la selecciona en el texto.
function revealMatch() {
  const cur = marks.querySelector('mark.cur');
  if (!cur) return;
  const top = cur.offsetTop, left = cur.offsetLeft, h = text.clientHeight, w = text.clientWidth;
  if (top < text.scrollTop + 20 || top > text.scrollTop + h - 40) text.scrollTop = Math.max(0, top - h / 3);
  if (left < text.scrollLeft || left + cur.offsetWidth > text.scrollLeft + w - 20) text.scrollLeft = Math.max(0, left - w / 3);
  text.setSelectionRange(found[foundAt], found[foundAt] + findInput.value.length);
}

function stepFind(delta) {
  if (!found.length) return;
  foundAt = (foundAt + delta + found.length) % found.length;
  paintMarks(findInput.value.length);
  $('#find-count').textContent = `${foundAt + 1} de ${found.length}${found.length >= MAX_MATCHES ? '+' : ''}`;
  revealMatch();
}

function openFind() {
  if (!conf) return;
  const bar = $('#conf-find');
  bar.hidden = false;
  // Lo seleccionado en el editor (una sola línea) pasa a ser lo buscado.
  const sel = text.value.slice(text.selectionStart, text.selectionEnd);
  if (sel && !sel.includes('\n') && sel.length < 200) findInput.value = sel;
  updateConf();
  findInput.focus();
  findInput.select();
  runFind(true);
}

function closeFind() {
  $('#conf-find').hidden = true;
  found = [];
  foundAt = -1;
  marks.textContent = '';
}

// Reemplaza con insertText para que Ctrl+Z lo pueda deshacer.
function replaceRange(start, end, value) {
  text.focus();
  text.setSelectionRange(start, end);
  if (!document.execCommand('insertText', false, value)) {
    text.setRangeText(value, start, end, 'end');
    text.dispatchEvent(new Event('input'));
  }
}

$('#conf-find-open').onclick = openFind;
$('#find-close').onclick = () => { closeFind(); text.focus(); };
$('#find-next').onclick = () => stepFind(1);
$('#find-prev').onclick = () => stepFind(-1);
$('#find-case').onchange = () => runFind(true);
findInput.addEventListener('input', () => runFind(true));
findInput.addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); stepFind(e.shiftKey ? -1 : 1); }
  if (e.key === 'Escape') { e.preventDefault(); closeFind(); text.focus(); }
});
$('#replace-text').addEventListener('keydown', (e) => {
  if (e.key === 'Enter') { e.preventDefault(); $('#replace-one').click(); }
  if (e.key === 'Escape') { e.preventDefault(); closeFind(); text.focus(); }
});
$('#replace-one').onclick = () => {
  if (!found.length || text.readOnly) return;
  const at = found[foundAt], value = $('#replace-text').value;
  replaceRange(at, at + findInput.value.length, value);
  // Sigue con la siguiente, después de lo reemplazado.
  text.setSelectionRange(at + value.length, at + value.length);
  runFind(true);
  $('#replace-text').focus();
};
$('#replace-all').onclick = () => {
  const re = findRegex();
  if (!re || !found.length || text.readOnly) return;
  const n = found.length, value = $('#replace-text').value;
  // Todo de una vez, como un solo paso de deshacer.
  replaceRange(0, text.value.length, text.value.replace(re, () => value));
  runFind(false);
  toast(n === 1 ? 'Se reemplazó 1 coincidencia.' : `Se reemplazaron ${n} coincidencias.`);
};
// Ctrl+F (⌘F en Mac) con la pestaña Archivos abierta busca en el archivo, no en la página.
document.addEventListener('keydown', (e) => {
  if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'f' && conf && !$('#conf-panel').hidden
      && view === 'instances' && !document.querySelector('dialog[open]')) {
    e.preventDefault();
    openFind();
  }
  if (e.key === 'F3' && !$('#conf-find').hidden) { e.preventDefault(); stepFind(e.shiftKey ? -1 : 1); }
});

// ---------- Editor de código reutilizable ----------
// Números de línea, colores según el tipo de archivo y buscar/reemplazar, como el de la
// pestaña Archivos, pero armado dentro de cualquier contenedor (el de las apps).
function codeEditor(host) {
  const input = el('input', { type: 'search', placeholder: 'Buscar en el archivo', 'aria-label': 'Buscar en el archivo', autocomplete: 'off', spellcheck: false });
  const count = el('span', { className: 'find-count', 'aria-live': 'polite' });
  const prev = el('button', { type: 'button', textContent: '↑', title: 'Anterior (Mayús+Enter)', 'aria-label': 'Coincidencia anterior' });
  const next = el('button', { type: 'button', textContent: '↓', title: 'Siguiente (Enter)', 'aria-label': 'Coincidencia siguiente' });
  const caseBox = el('input', { type: 'checkbox' });
  const close = el('button', { type: 'button', className: 'link', textContent: '✕', title: 'Cerrar (Escape)', 'aria-label': 'Cerrar la búsqueda' });
  const replaceInput = el('input', { placeholder: 'Reemplazar con', 'aria-label': 'Reemplazar con', autocomplete: 'off', spellcheck: false });
  const one = el('button', { type: 'button', textContent: 'Reemplazar' }), all = el('button', { type: 'button', textContent: 'Reemplazar todos' });
  const replaceRow = el('div', { className: 'find-row' }, replaceInput, one, all);
  const bar = el('div', { className: 'find-bar', role: 'search', hidden: true },
    el('div', { className: 'find-row' }, input, count, prev, next, el('label', { className: 'check' }, caseBox, ' Distinguir mayúsculas'), close), replaceRow);
  const lines = el('pre', { className: 'gutter', 'aria-hidden': 'true' });
  const marks = el('pre', { className: 'hl marks', 'aria-hidden': 'true' }), paint = el('pre', { className: 'hl', 'aria-hidden': 'true' });
  const area = el('textarea', { spellcheck: false, autocomplete: 'off', autocapitalize: 'off', wrap: 'off' });
  const box = el('div', { className: 'editor' }, lines, el('div', { className: 'code' }, marks, paint, area));
  host.replaceChildren(bar, box);

  let kind = null, found = [], at = -1, queued = false;
  const ed = { area, onInput: null };

  function repaint() {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => {
      queued = false;
      const src = area.value;
      paint.innerHTML = (kind && src.length < 300_000 ? SYNTAX[kind](src) : escHtml(src)) + '\n';
      paint.scrollTop = area.scrollTop;
      paint.scrollLeft = area.scrollLeft;
    });
    const n = area.value.split('\n').length;
    if (lines.dataset.n != n) { lines.dataset.n = n; lines.textContent = Array.from({ length: n }, (_, i) => i + 1).join('\n'); }
    lines.scrollTop = area.scrollTop;
  }
  const regex = () => input.value ? new RegExp(input.value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), caseBox.checked ? 'g' : 'gi') : null;
  function mark() {
    if (!found.length) { marks.textContent = ''; return; }
    const src = area.value, len = input.value.length;
    let out = '', last = 0;
    found.forEach((i, n) => { out += escHtml(src.slice(last, i)) + `<mark${n === at ? ' class="cur"' : ''}>${escHtml(src.slice(i, i + len))}</mark>`; last = i + len; });
    marks.innerHTML = out + escHtml(src.slice(last)) + '\n';
    marks.scrollTop = area.scrollTop;
    marks.scrollLeft = area.scrollLeft;
  }
  function counter() {
    count.textContent = !input.value ? '' : found.length ? `${at + 1} de ${found.length}${found.length >= MAX_MATCHES ? '+' : ''}` : 'Sin resultados';
    count.classList.toggle('none', !!input.value && !found.length);
    for (const b of [prev, next, one, all]) b.disabled = !found.length;
  }
  function reveal() {
    const cur = marks.querySelector('mark.cur');
    if (!cur) return;
    const h = area.clientHeight, w = area.clientWidth;
    if (cur.offsetTop < area.scrollTop + 20 || cur.offsetTop > area.scrollTop + h - 40) area.scrollTop = Math.max(0, cur.offsetTop - h / 3);
    if (cur.offsetLeft < area.scrollLeft || cur.offsetLeft + cur.offsetWidth > area.scrollLeft + w - 20) area.scrollLeft = Math.max(0, cur.offsetLeft - w / 3);
    area.setSelectionRange(found[at], found[at] + input.value.length);
  }
  function run(jump) {
    const re = regex();
    found = [];
    if (re) for (const m of area.value.matchAll(re)) { found.push(m.index); if (found.length >= MAX_MATCHES) break; }
    if (!found.length) at = -1;
    else if (jump || at < 0) { const from = area.selectionStart ?? 0; at = Math.max(0, found.findIndex((i) => i >= from)); }
    else at = Math.min(at, found.length - 1);
    mark();
    counter();
    if (jump && found.length) reveal();
  }
  function step(d) {
    if (!found.length) return;
    at = (at + d + found.length) % found.length;
    mark();
    counter();
    reveal();
  }
  function replace(start, end, value) {
    area.focus();
    area.setSelectionRange(start, end);
    if (!document.execCommand('insertText', false, value)) { area.setRangeText(value, start, end, 'end'); area.dispatchEvent(new Event('input')); }
  }
  // Abre la búsqueda. Con `line`, la primera coincidencia es la de esa línea o la siguiente.
  ed.openFind = (term, line = 0) => {
    bar.hidden = false;
    replaceRow.hidden = area.readOnly;
    const sel = term ?? area.value.slice(area.selectionStart, area.selectionEnd);
    if (sel && !sel.includes('\n') && sel.length < 200) input.value = sel;
    input.focus();
    input.select();
    if (term !== undefined) {
      const start = area.value.split('\n').slice(0, Math.max(0, line - 1)).reduce((n, l) => n + l.length + 1, 0);
      area.setSelectionRange(start, start);
    }
    run(true);
  };
  ed.closeFind = () => { bar.hidden = true; found = []; at = -1; marks.textContent = ''; };
  // Carga un texto: el tipo de archivo sale de la ruta.
  ed.set = (text, path, writable = true) => {
    kind = syntaxOf(path);
    area.value = text;
    area.readOnly = !writable;
    area.scrollTop = area.scrollLeft = 0;
    area.setSelectionRange(0, 0);
    ed.closeFind();
    repaint();
  };
  ed.focus = () => area.focus();
  Object.defineProperty(ed, 'value', { get: () => area.value });

  area.addEventListener('input', () => { repaint(); if (!bar.hidden) run(false); ed.onInput?.(); });
  area.addEventListener('scroll', () => {
    lines.scrollTop = paint.scrollTop = marks.scrollTop = area.scrollTop;
    paint.scrollLeft = marks.scrollLeft = area.scrollLeft;
  });
  let escaped = false;
  area.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') { escaped = true; return; }
    if (e.key === 'Tab' && !escaped && !e.shiftKey && !area.readOnly) { e.preventDefault(); document.execCommand('insertText', false, '  '); }
    escaped = false;
  });
  // Ctrl+F dentro del editor busca en el archivo; F3 salta entre coincidencias.
  host.addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'f') { e.preventDefault(); e.stopPropagation(); ed.openFind(); }
    if (e.key === 'F3' && !bar.hidden) { e.preventDefault(); step(e.shiftKey ? -1 : 1); }
  });
  input.addEventListener('input', () => run(true));
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') { e.preventDefault(); step(e.shiftKey ? -1 : 1); }
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); ed.closeFind(); area.focus(); }
  });
  replaceInput.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') { e.preventDefault(); one.click(); }
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); ed.closeFind(); area.focus(); }
  });
  caseBox.onchange = () => run(true);
  prev.onclick = () => step(-1);
  next.onclick = () => step(1);
  close.onclick = () => { ed.closeFind(); area.focus(); };
  one.onclick = () => {
    if (!found.length || area.readOnly) return;
    const i = found[at], value = replaceInput.value;
    replace(i, i + input.value.length, value);
    area.setSelectionRange(i + value.length, i + value.length);
    run(true);
    replaceInput.focus();
  };
  all.onclick = () => {
    const re = regex();
    if (!re || !found.length || area.readOnly) return;
    const n = found.length, value = replaceInput.value;
    replace(0, area.value.length, area.value.replace(re, () => value));
    run(false);
    toast(n === 1 ? 'Se reemplazó 1 coincidencia.' : `Se reemplazaron ${n} coincidencias.`);
  };
  return ed;
}

const openConf = attempt(async (path, guard = true) => {
  if (!path) { showFile(null); return; }
  if (guard && conf?.file.path !== path && !(await leaveConf())) return;
  const id = current;
  const data = await api(`/instances/${id}/conf/file?path=${encodeURIComponent(path)}`);
  if (id !== current) return;
  data.original = data.file.text;
  showFile(data);
});

$('#conf-edit').onclick = attempt(async () => {
  let ok = false;
  try { ok = localStorage.getItem('tp-edit-ok') === '1'; } catch {}
  if (isOwn(conf?.file.path)) ok = true; // la configuración de tu app no es de Tomcat
  if (!ok) {
    const yes = await ask('Edición avanzada', [
      'Lo común es más seguro desde los formularios: usuarios en la pestaña Usuarios, y puertos, memoria y opciones de Java en Ajustes.',
      'Aquí puedes cambiar cualquier cosa. El panel revisa el XML y guarda la versión anterior en el historial, pero un valor incorrecto puede impedir que Tomcat arranque.',
    ], 'Entendido, editar', 'warning solid');
    if (!yes) return;
    try { localStorage.setItem('tp-edit-ok', '1'); } catch {}
  }
  confEditing = true;
  text.readOnly = false;
  updateConf();
  text.focus();
});

$('#conf-discard').onclick = attempt(async () => {
  if (!(await leaveConf())) return;
  text.value = conf.original;
  updateConf();
});

// Ve a una línea del editor, para señalar dónde está un error.
function goToLine(n) {
  const lines = text.value.split('\n');
  const start = lines.slice(0, n - 1).reduce((sum, l) => sum + l.length + 1, 0);
  text.focus();
  text.setSelectionRange(start, start + (lines[n - 1]?.length ?? 0));
  text.scrollTop = Math.max(0, (n - 5) * parseFloat(getComputedStyle(text).lineHeight));
}

// Diferencias por líneas: recorta lo igual al principio y al final y compara el resto.
function diffLines(a, b) {
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let endA = a.length, endB = b.length;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) { endA--; endB--; }
  const x = a.slice(start, endA), y = b.slice(start, endB);
  const mid = [];
  if (x.length * y.length > 4e6) { // demasiado grande para comparar línea a línea
    x.forEach((l) => mid.push(['del', l]));
    y.forEach((l) => mid.push(['add', l]));
  } else {
    const w = y.length + 1, lcs = new Uint32Array((x.length + 1) * w);
    for (let i = x.length - 1; i >= 0; i--)
      for (let j = y.length - 1; j >= 0; j--)
        lcs[i * w + j] = x[i] === y[j] ? lcs[(i + 1) * w + j + 1] + 1 : Math.max(lcs[(i + 1) * w + j], lcs[i * w + j + 1]);
    let i = 0, j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) { mid.push(['same', x[i]]); i++; j++; }
      else if (j < y.length && (i === x.length || lcs[i * w + j + 1] >= lcs[(i + 1) * w + j])) mid.push(['add', y[j++]]);
      else mid.push(['del', x[i++]]);
    }
  }
  return [...a.slice(0, start).map((l) => ['same', l]), ...mid, ...a.slice(endA).map((l) => ['same', l])];
}

function renderDiff(ops) {
  const CONTEXT = 3, out = [];
  let oldN = 0, newN = 0, skipped = 0;
  const near = (k) => ops.slice(Math.max(0, k - CONTEXT), k + CONTEXT + 1).some(([t]) => t !== 'same');
  ops.forEach(([type, line], k) => {
    if (type !== 'add') oldN++;
    if (type !== 'del') newN++;
    if (type === 'same' && !near(k)) { skipped++; return; }
    if (skipped) { out.push(el('div', { className: 'skip', textContent: `… ${skipped} líneas sin cambios` })); skipped = 0; }
    const mark = { same: ' ', add: '+', del: '−' }[type];
    out.push(el('div', { className: type === 'same' ? '' : type },
      el('span', { textContent: `${type === 'add' ? newN : oldN} ${mark}` }), line));
  });
  if (skipped) out.push(el('div', { className: 'skip', textContent: `… ${skipped} líneas sin cambios` }));
  return out;
}

$('#conf-save').onclick = () => {
  const ops = diffLines(conf.original.split('\n'), text.value.split('\n'));
  const added = ops.filter(([t]) => t === 'add').length, removed = ops.filter(([t]) => t === 'del').length;
  $('#diff-title').textContent = `¿Guardar ${conf.file.path}?`;
  $('#diff-summary').textContent = `${added} ${added === 1 ? 'línea agregada' : 'líneas agregadas'}, ${removed} ${removed === 1 ? 'quitada' : 'quitadas'}.` +
    (conf.file.exists ? ' La versión actual se guarda en el historial.' : '');
  $('#diff').replaceChildren(...renderDiff(ops));
  $('#diff-effect').textContent = conf.effect;
  $('#diff-dialog .form-error').textContent = '';
  $('#diff-save').disabled = false;
  $('#diff-dialog').showModal();
};

$('#diff-save').onclick = async () => {
  const error = $('#diff-dialog .form-error'), button = $('#diff-save');
  error.textContent = '';
  button.disabled = true;
  const id = current, path = conf.file.path, body = { path, text: text.value, version: conf.file.version };
  try {
    const r = await api(`/instances/${id}/conf/file`, 'PUT', body);
    $('#diff-dialog').close();
    if (id !== current || conf?.file.path !== path) return;
    await openConf(path, false); // trae la versión, el historial y si el archivo es nuevo
    const note = $('#conf-note');
    note.className = `notice ${r.warnings.length ? 'warn' : 'ok'}`;
    const restart = r.running && r.effect.startsWith('Reinicia');
    note.replaceChildren(el('span', { textContent: ['Guardado.', ...r.warnings, r.running ? r.effect : 'Se aplicará cuando inicies Tomcat.'].join(' ') }));
    if (restart) note.append(el('button', { className: 'warning', textContent: 'Reiniciar ahora', onclick: () => act('restart') }));
    note.hidden = false;
  } catch (e) {
    error.textContent = e.message;
    button.disabled = false;
    const line = e.message.match(/línea (\d+)/);
    if (line) {
      $('#diff-dialog').close();
      goToLine(+line[1]);
      toast(e.message);
    }
  }
};

$('#conf-history').onclick = () => {
  $('#conf-history-title').textContent = `Historial de ${conf.file.path}`;
  $('#conf-history-rows').replaceChildren(...conf.backups.map((b) => el('tr', {},
    el('td', { textContent: stampDate(b.stamp, true) }),
    el('td', { className: 'num', textContent: size(b.size) }),
    el('td', { className: 'row-actions' }, el('button', { textContent: 'Cargar en el editor', onclick: () => loadBackup(b.stamp) })))));
  $('#conf-history-dialog').showModal();
};

const loadBackup = attempt(async (stamp) => {
  const { text: old } = await api(`/instances/${current}/conf/backup?path=${encodeURIComponent(conf.file.path)}&backup=${encodeURIComponent(stamp)}`);
  if (dirty() && !(await leaveConf())) return;
  $('#conf-history-dialog').close();
  confEditing = true;
  text.readOnly = !conf.file.writable;
  text.value = old;
  updateConf();
  toast(`Cargada la versión del ${stampDate(stamp)}. Revísala y guárdala para volver a ella.`);
});

// ---------- Registrar y editar ----------

const dialog = $('#instance-dialog'), form = $('#instance-form');
const FIELDS = ['name', 'home', 'base', 'java_home', 'java_opts', 'service', 'manager_user', 'manager_password'];
let editing = null;

function openForm(i) {
  editing = i?.id ?? null;
  form.reset();
  form.querySelector('.form-error').textContent = '';
  form.querySelector('h3').textContent = i ? `Editar ${i.config.name}` : 'Agregar instancia';
  for (const f of FIELDS) form.elements[f].value = i?.config[f] ?? '';
  form.elements.manager_password.placeholder = i?.manager_password_set ? 'Sin cambios' : '';
  form.querySelector('details').open = FIELDS.slice(2).some((f) => i?.config[f]);
  $('#auto-manager').checked = true;
  syncAutoManager();
  dialog.showModal();
}
let lost = [];
$('#add').onclick = $('#add-first').onclick = async () => {
  lost = await api('/instances/unregistered').catch(() => []);
  $('#choose-recover').hidden = lost.length === 0;
  $('#recover-title').textContent = `Recuperar una instancia del panel (${lost.length})`;
  $('#add-dialog').showModal();
  loadJavaHomes();
};
$('#choose-recover').onclick = () => { $('#add-dialog').close(); openRecover(); };

const openRecover = attempt(async () => {
  const error = $('#recover-dialog .form-error');
  error.textContent = '';
  $('#recover-rows').replaceChildren(...lost.map((f) => {
    const name = el('input', { value: f.name ?? '', placeholder: 'Nombre', ariaLabel: `Nombre para ${f.folder}` });
    const v = f.version;
    const from = { ficha: 'según su ficha', logs: 'según sus logs', conf: 'según sus archivos de conf' };
    const version = v
      ? [el('span', { textContent: `Tomcat ${v.number}` }), el('small', { textContent: from[v.from] })]
      : [el('span', { className: 'form-error', textContent: 'No identificada' })];
    if (v && !v.installed) version.push(el('small', { className: 'form-error', textContent: 'No está descargada. Descárgala en Configuración → Versiones de Tomcat.' }));
    const add = el('button', { className: 'primary', textContent: 'Agregar', disabled: !v?.installed });
    add.onclick = async () => {
      error.textContent = '';
      add.disabled = true;
      try {
        const r = await api('/instances/recover', 'POST', { folder: f.folder, name: name.value });
        $('#recover-dialog').close();
        current = null;
        await refresh();
        select(r.id);
        toast(r.running ? 'Instancia recuperada. Estaba encendida: ya puedes administrarla.' : 'Instancia recuperada.');
      } catch (e) {
        error.textContent = e.message;
        add.disabled = false;
      }
    };
    return el('tr', {},
      el('td', {}, name),
      el('td', {}, ...version),
      el('td', { textContent: f.ports?.join(', ') ?? '' }),
      el('td', {}, el('code', { textContent: f.folder }),
        el('small', { textContent: [f.running && 'Encendida', f.modified && `creada ${date(f.modified)}`].filter(Boolean).join(' · ') })),
      el('td', { className: 'row-actions' }, add));
  }));
  $('#recover-dialog').showModal();
});
$('#choose-register').onclick = () => { $('#add-dialog').close(); openForm(null); };
$('#choose-create').onclick = () => { $('#add-dialog').close(); openCreate(); };

// Con un usuario propio escrito, el panel no crea el suyo.
function syncAutoManager() {
  const own = form.elements.manager_user.value.trim() !== '';
  $('#auto-manager').disabled = own;
  $('#auto-manager-row').classList.toggle('muted', own);
}
form.elements.manager_user.addEventListener('input', syncAutoManager);

form.addEventListener('submit', async (e) => {
  e.preventDefault();
  const body = Object.fromEntries(FIELDS.map((f) => [f, form.elements[f].value]));
  const auto = !editing && $('#auto-manager').checked && !$('#auto-manager').disabled;
  let id;
  try {
    ({ id } = await api(editing ? `/instances/${editing}` : '/instances', editing ? 'PUT' : 'POST', body));
  } catch (err) {
    form.querySelector('.form-error').textContent = err.message;
    return;
  }
  dialog.close();
  current = null;
  let note = '';
  if (auto) {
    // La instancia ya quedó registrada: si esto falla, se puede repetir desde Ajustes.
    try {
      const r = await api(`/instances/${id}/manager-user`, 'POST');
      note = !r.manager_installed ? 'Acceso al Manager configurado, pero esta instancia no tiene la app manager: instálala para ver las sesiones.'
        : r.running ? 'Acceso al Manager configurado. Reinicia Tomcat para que lo tome.'
        : 'Acceso al Manager configurado.';
    } catch (err) {
      note = `Instancia registrada, pero no pude configurar el acceso al Manager: ${err.message} Puedes reintentarlo en Ajustes → Acceso al Manager.`;
    }
  }
  await refresh();
  select(id);
  if (note) toast(note);
});

$('#manager-auto').onclick = attempt(async () => {
  const i = selected();
  const yes = await ask(`¿Configurar el acceso al Manager de ${i.config.name}?`, [
    'El panel agrega su usuario tomcat-panel, con una clave aleatoria, en conf/tomcat-users.xml. Antes guarda una copia del archivo.',
    'Si ya lo había creado antes, solo le cambia la clave.',
  ], 'Configurar');
  if (!yes) return;
  const r = await api(`/instances/${i.id}/manager-user`, 'POST');
  await refresh();
  loadSettings();
  const notes = [];
  if (!r.manager_installed) notes.push('Esta instancia no tiene la app manager: instálala para ver las sesiones.');
  notes.push(r.running ? 'Reinicia Tomcat para que lo tome.' : 'Se aplicará cuando inicies Tomcat.');
  toast(`Usuario del Manager configurado. ${notes.join(' ')}`);
});

$('#remove').onclick = attempt(async () => {
  const i = selected();
  if (i.running) throw new Error('Detén Tomcat antes de quitar la instancia: si no, seguiría encendido sin que el panel lo vea.');
  const lines = [];
  let files = null;
  if (i.owned) {
    files = el('input', { type: 'checkbox' });
    lines.push('La creó el panel, así que también puede borrar su carpeta: configuración, apps, logs y respaldos.');
    lines.push(el('label', { className: 'check' }, files, ' Borrar también su carpeta'));
  } else {
    lines.push('Tomcat, sus archivos y sus respaldos no se tocan. Podrás registrarlo otra vez.');
  }
  if (!(await ask(`¿Quitar ${i.config.name} del panel?`, lines, 'Quitar', 'danger solid', { text: i.config.name }))) return;
  const r = await api(`/instances/${i.id}${files?.checked ? '?files=true' : ''}`, 'DELETE');
  await refresh();
  if (r.detail) toast(r.detail);
  else if (i.owned) toast('Su carpeta sigue guardada: puedes volver a agregarla desde Agregar instancia → Recuperar.');
});

// El historial se filtra en el servidor: así se busca en todos los meses, no solo en lo último.
const AUDIT_FIELDS = { from: '#audit-from', to: '#audit-to', user: '#audit-user', instance: '#audit-instance', result: '#audit-result', q: '#audit-filter' };
function auditQuery() {
  const q = new URLSearchParams();
  for (const [k, sel] of Object.entries(AUDIT_FIELDS)) { const v = $(sel).value.trim(); if (v) q.set(k, v); }
  return q;
}
function fillSelect(sel, all, values) {
  const keep = $(sel).value;
  $(sel).replaceChildren(el('option', { value: '', textContent: all }), ...values.map((v) => el('option', { value: v, textContent: v })));
  // Lo elegido se conserva aunque en estas fechas no aparezca.
  if (keep && !values.includes(keep)) $(sel).append(el('option', { value: keep, textContent: keep }));
  $(sel).value = keep;
}
let auditSeq = 0;
const loadAudit = attempt(async () => {
  const q = auditQuery(), seq = ++auditSeq;
  $('#audit-export').href = `/api/audit.csv${q.size ? `?${q}` : ''}`;
  const d = await api(`/audit${q.size ? `?${q}` : ''}`);
  if (seq !== auditSeq) return; // llegó una respuesta más nueva
  fillSelect('#audit-user', 'Todos', d.users);
  // Solo un admin ve lo de todos; los demás, sus propios movimientos.
  $('#audit-hint').textContent = me?.role === 'admin'
    ? 'Acciones realizadas en el panel: quién, desde qué IP, cuándo y con qué resultado. Se guarda un archivo por mes.'
    : 'Tus acciones en el panel: desde qué IP, cuándo y con qué resultado. Los administradores ven las de todos.';
  fillSelect('#audit-instance', 'Todas', d.instances);
  $('#audit-retention').value = String(d.retention);
  if (d.oldest) $('#audit-from').min = $('#audit-to').min = `${d.oldest}-01`;
  const names = { ok: 'Correcto', warn: 'Con aviso', error: 'Error' };
  const filtered = q.size > 0;
  $('#audit-count').textContent = d.total === 0 ? (filtered ? 'Ningún evento coincide.' : 'Todavía no hay eventos.')
    : d.total > d.rows.length ? `${d.total} eventos${filtered ? ' coinciden' : ''}. Se muestran los ${d.rows.length} más recientes; el CSV los trae todos.`
    : `${d.total} ${d.total === 1 ? 'evento' : 'eventos'}${filtered ? (d.total === 1 ? ' coincide' : ' coinciden') : ''}.`;
  $('#audit-rows').replaceChildren(...(d.rows.length ? d.rows.map((r) => el('tr', {},
    el('td', { textContent: r.time }), el('td', {}, r.user ?? '', r.ip ? el('small', { textContent: r.ip }) : null), el('td', { textContent: r.instance }), el('td', { textContent: r.action }),
    el('td', { className: r.result }, names[r.result] ?? r.result, r.detail ? el('small', { textContent: r.detail }) : null)))
    : [el('tr', {}, el('td', { colSpan: 5, className: 'muted', textContent: filtered ? 'Ningún evento coincide con los filtros.' : 'Todavía no hay eventos.' }))]));
});
$('#audit-reload').onclick = loadAudit;
for (const k of ['from', 'to', 'user', 'instance', 'result']) $(AUDIT_FIELDS[k]).onchange = loadAudit;
let auditTyping = null;
$('#audit-filter').oninput = () => { clearTimeout(auditTyping); auditTyping = setTimeout(loadAudit, 300); };
$('#audit-clear').onclick = () => { for (const sel of Object.values(AUDIT_FIELDS)) $(sel).value = ''; loadAudit(); };
$('#audit-retention').onchange = attempt(async (e) => {
  const sel = e.target, months = Number(sel.value);
  const oldest = new Date(); oldest.setMonth(oldest.getMonth() - months + 1);
  const from = `${oldest.getFullYear()}-${String(oldest.getMonth() + 1).padStart(2, '0')}`;
  if (months && !(await ask(`¿Guardar solo ${months} meses de historial?`, [
    `Se borran ahora los meses anteriores a ${from}, y cada mes nuevo borra el más viejo.`,
    'Si necesitas conservarlos, exporta antes el CSV.',
  ], 'Guardar', 'warning solid'))) { loadAudit(); return; }
  try {
    const r = await api('/audit/retention', 'PUT', { months });
    toast(r.removed.length ? `Retención guardada. Se borraron: ${r.removed.join(', ')}.` : 'Retención guardada.');
  } finally { loadAudit(); }
});

document.querySelectorAll('[data-close]').forEach((b) => (b.onclick = () => b.closest('dialog').close()));

start();
