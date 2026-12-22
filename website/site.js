'use strict';
// The page is a small driftwm: windows on an endless canvas, the screen is a camera.
(() => {
  // Every flight is a critically damped spring at this rate per second: it lands when driftwm's camera
  // does (camera_speed 0.3 per 60 Hz frame), about 0.42 s for 1000 px.
  const K = 28;
  const ARRIVAL_K = 8;
  // A flight lands once less than this many device px of movement are left anywhere on the screen.
  const LAND = 0.1;
  // Longest frame, in ms, that moves the view by its own time. A longer one is a stall (long task, hidden tab).
  const MAX_DT = 100;
  const ZOOM_STEP = 1.1;
  const PINCH_MAX = 1.5;
  // driftwm's zoom.interact_min, 0.5 there: higher, so that All windows is below it on a big screen too.
  const INTERACT_MIN = 0.75;
  // Screen px from the edge where a window drag moves the view; a finger covers more of a small screen.
  const EDGE = { mouse: 100, touch: 48 };
  const GAP = 12;
  const SNAP_CATCH = 24;
  const SNAP_BREAK = 32;
  const MARGIN_X = 40;
  const MARGIN_X_NARROW = 12;
  // A window that would be shown smaller is shown at this zoom from its top left corner, to pan across.
  const READABLE = 0.6;
  const MARGIN_Y = 64;
  // driftwm's fling half-life at its default drift of 0.5.
  const FLING = 0.05 * Math.sqrt(2.3 / 0.05);
  const COAST_STOP = 15;
  const COAST_MIN_WHEEL = 300;
  // WHEEL_PAN scales a trackpad pan; WHEEL_DRIFT scales the drift where the browser ends its wheel events at lift-off.
  // On Linux the browsers turn a swipe into far more px than driftwm moves the view for it, Chromium twice as many
  // as Firefox. A page sees those px only, not the fingers' way, so the browser's name has to tell.
  const wheelFeel = ua => {
    // Safari, Firefox and Chrome on macOS felt the same, and slow at 1.
    if (/Macintosh|Mac OS X/.test(ua)) return [1.5, 1];
    if (!/Linux/.test(ua) || /Android|CrOS/.test(ua)) return [1, 1];
    return /Firefox\//.test(ua) ? [0.4, 0.7] : /Chrome\//.test(ua) ? [0.15, 0.7] : [1, 1];
  };
  const [WHEEL_PAN, WHEEL_DRIFT] = wheelFeel(navigator.userAgent);
  const WHEEL_BURST_GAP = 200;
  const WHEEL_SILENCE = 40;
  const VELOCITY_WINDOW = 80;
  const TOUCH_SLOP = 6;
  const SHARP_AFTER = 150;
  // Ms of no resize before a grown window may open the canvas: a video entering or leaving fullscreen passes
  // through the screen's size.
  const SETTLE = 200;
  // Screen px of Shift + arrow and of Shift + one notch of a mouse wheel.
  const STEP = 120;
  const SWATCH = { w: 260, h: 120 };
  // Between the dots of the two grid wallpapers.
  const DOTS = 80;
  const DIRS = { left: [-1, 0], right: [1, 0], up: [0, -1], down: [0, 1] };
  const ARROWS = { ArrowLeft: 'left', ArrowRight: 'right', ArrowUp: 'up', ArrowDown: 'down' };
  const BOOKMARKS = ['suspend', 'rules', 'about', 'script'];
  const VERTEX = `attribute vec2 a_pos;
varying vec2 v_coords;
void main() {
    v_coords = vec2(a_pos.x, -a_pos.y) * 0.5 + 0.5;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}`;

  const root = document.documentElement;
  const viewport = document.getElementById('viewport');
  const world = document.getElementById('world');
  const monitor = document.querySelector('.monitor');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const inCanvas = () => root.classList.contains('canvas');
  // Only the browser's own pinch undoes the browser's zoom: while the page is zoomed, touches and a trackpad's pinch
  // belong to the browser. style.css lets it have the touches by the class.
  const magnified = () => !!window.visualViewport && visualViewport.scale > 1.01;
  const showMagnified = () => root.classList.toggle('magnified', magnified());
  // A fullscreen video covers the canvas: input is the video's, and the screen's size is not the window's.
  const covered = () => !!document.fullscreenElement;
  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
  const now = () => performance.now();
  let vw = innerWidth;
  let vh = innerHeight;
  // The middle of the view in canvas px and w = 1 / zoom, with their speeds per second.
  const cam = { x: 0, y: 0, w: 1, vx: 0, vy: 0, vw: 0 };
  const zoom = () => 1 / cam.w;

  const read = (el, name) => parseFloat(getComputedStyle(el).getPropertyValue(name));
  const frameOf = el => ({ x: read(el, '--x'), y: read(el, '--y'), w: read(el, '--w'), h: read(el, '--h') });
  const hero = document.getElementById('home');
  const heroFrame = frameOf(hero);
  const monitorFrame = frameOf(document.querySelector('.monitor'));
  const middle = r => ({ x: r.x + r.w / 2, y: r.y + r.h / 2 });
  const marginX = () => (vw < 600 ? MARGIN_X_NARROW : MARGIN_X);
  function fitView(r, least = READABLE) {
    const [roomX, roomY] = [vw - 2 * marginX(), vh - 2 * MARGIN_Y];
    const z = Math.min(1, Math.max(least, Math.min(roomX / r.w, roomY / r.h)));
    const at = middle(r);
    return { x: r.w * z > roomX ? r.x + roomX / 2 / z : at.x, y: r.h * z > roomY ? r.y + roomY / 2 / z : at.y, w: 1 / z };
  }
  let windows = [];
  let stops = [];
  let install = null;
  const video = document.getElementById('video');
  const clip = video.querySelector('video');
  // Home as places.css has it, wherever the video was dragged. The arrow keys start here but never lead back: only
  // windows are stops, as in driftwm.
  const homeRect = union([heroFrame, frameOf(video)]);
  const homeStop = { el: hero, rect: () => homeRect, view: homeView };
  const overview = () => fitView(union([heroFrame, monitorFrame, ...windows]), 0);
  const ALL = { view: overview };
  const stopFor = el => (el.closest('.hero') ? homeStop : stops.find(s => s.el === el.closest('.win')));
  const stopById = id => stops.find(s => id && s.el === document.getElementById(id)?.closest('.win'));
  const windowOf = el => windows.find(w => w.el === el);
  const hashOf = place => (stops.includes(place) ? place.el.id : '');

  function union(rects) {
    const x = Math.min(...rects.map(r => r.x));
    const y = Math.min(...rects.map(r => r.y));
    return { x, y, w: Math.max(...rects.map(r => r.x + r.w)) - x, h: Math.max(...rects.map(r => r.y + r.h)) - y };
  }

  const contains = (r, p) => p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h;

  // Zoomed out, a click on a window flies to it. Never at a zoom that some window is shown at, or it could not be used.
  const zoomedOut = () => zoom() < Math.min(INTERACT_MIN, ...stops.map(s => 1 / s.view().w));

  let rafId = 0;
  let lastFrame = 0;
  let frameBefore = 1000 / 60;
  let goal = null;
  let coast = null;
  let arrival = 0;
  // The stop or ALL the camera is at or heading to, until the user pans or zooms.
  let place = null;
  let back = null;
  let applied = '';
  let moved = false;
  let quietFocus = false;

  function heading() {
    if (goal) return { x: goal.x, y: goal.y, w: goal.w };
    if (!coast) return { x: cam.x, y: cam.y, w: cam.w };
    const travel = (coast.halfLife / Math.LN2) * cam.w;
    return { x: cam.x + coast.v.x * travel, y: cam.y + coast.v.y * travel, w: cam.w };
  }

  // Screen px per second of a coast, or of a pan that is still going on.
  const panSpeed = () => (coast ? coast.v : tracker.velocity());

  // Where a step starts from: the goal of a flight, or the place where a spring brings a pan to rest.
  function stepFrom() {
    if (goal || reduced) return heading();
    const v = panSpeed();
    return { x: cam.x + (v.x * cam.w) / K, y: cam.y + (v.y * cam.w) / K, w: cam.w };
  }

  // Direct input and jumps put the camera somewhere; whatever flight or coast was going stops.
  function setCamera(x, y, w) {
    halt();
    Object.assign(cam, { x, y, w });
    schedule();
  }

  function schedule() {
    if (rafId) return;
    rafId = requestAnimationFrame(frame);
    if (!lastFrame) lastFrame = now();
  }

  function frame(time) {
    rafId = 0;
    const took = time - lastFrame;
    // After a stall the view goes on by the time of the frame before it, so it does not leap.
    const dt = clamp(took > MAX_DT ? frameBefore : took, 0, MAX_DT) / 1000;
    [lastFrame, frameBefore] = [time, took];
    const carrying = holdsWindow() && dragged;
    if (goal) stepFlight(dt);
    else if (coast) stepCoast(dt);
    const atEdge = carrying && !goal && edgePan(dt);
    if (carrying) placeDragged();
    if (inCanvas()) applyCamera();
    drawGround(time);
    const moving = goal || coast || atEdge;
    if (moving || ground.pending || animates(ground.active)) schedule();
    else lastFrame = 0;
    if (moved && !moving && !busy() && inCanvas()) {
      moved = false;
      startSwatches();
    }
  }

  function applyCamera() {
    const z = zoom();
    const transform = `translate3d(${vw / 2 - cam.x * z}px, ${vh / 2 - cam.y * z}px, 0) scale(${z})`;
    if (transform === applied) return;
    applied = world.style.transform = transform;
    if (!shownZoom) shownZoom = z;
    // A two-finger pan moves the zoom by rounding alone.
    else if (Math.abs(z / shownZoom - 1) > 1e-9) {
      shownZoom = z;
      keepPictures();
    }
    root.classList.toggle('far', zoomedOut());
    monitor.style.setProperty('--z', z);
    moved = true;
    showPosition();
    if (!ground.active) cssGround();
  }

  // While the zoom changes, the browser scales its pictures of the windows: drawing them again at every step takes
  // longer than a frame on a slow device. Once the zoom rests they are drawn again, sharp.
  let [shownZoom, sharpen] = [0, 0];
  function keepPictures() {
    root.classList.add('zooming');
    clearTimeout(sharpen);
    // Two frames too: a step slower than the wait means the zoom is still changing.
    const mine = (sharpen = setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(() => {
      if (sharpen === mine) root.classList.remove('zooming');
    })), SHARP_AFTER));
  }

  const zoomButton = document.querySelector('.zoombar .zoom');
  const position = document.querySelector('.where');
  function showPosition() {
    const percent = Math.round(zoom() * 100) + '%';
    if (zoomButton.textContent !== percent) {
      zoomButton.textContent = percent;
      zoomButton.setAttribute('aria-label', percent + ', zoom to 100%');
    }
    const home = homeView();
    const text = `x ${Math.round(cam.x - home.x)}  y ${Math.round(home.y - cam.y) || 0}`;
    if (position.textContent !== text) position.textContent = text;
  }

  function stopArrival() {
    clearTimeout(arrival);
    arrival = 0;
  }

  // The camera stops where it is, short of the place it was heading to.
  function halt() {
    if (goal || coast || arrival) place = null;
    goal = coast = null;
    Object.assign(cam, { vx: 0, vy: 0, vw: 0 });
    stopArrival();
  }

  const jump = view => setCamera(view.x, view.y, view.w);

  // A flight starts at the speed the camera has, from a running flight, a coast or a pan that ends right then.
  function fly(view, k = K) {
    stopArrival();
    dropWheelBurst();
    if (reduced) return jump(view);
    if (!goal) {
      const v = panSpeed();
      Object.assign(cam, { vx: v.x * cam.w, vy: v.y * cam.w, vw: 0 });
    }
    coast = null;
    goal = { x: view.x, y: view.y, w: view.w, k };
    for (const axis of ['x', 'y', 'w']) capSpeed(axis);
    schedule();
  }

  // Towards the goal at most k |e|, so a flight never overshoots; speed away from it is kept and turns smoothly.
  function capSpeed(axis) {
    const e = cam[axis] - goal[axis];
    const v = cam['v' + axis];
    if (v * e < 0 && Math.abs(v) > goal.k * Math.abs(e)) cam['v' + axis] = -goal.k * e;
  }

  // The exact step of the spring, the same for x, y and w, so a flight from rest is one straight zoom about a fixed point.
  function stepFlight(dt) {
    const before = remaining();
    const { k } = goal;
    const decay = Math.exp(-k * dt);
    for (const axis of ['x', 'y', 'w']) {
      const e = cam[axis] - goal[axis];
      const v = cam['v' + axis];
      const c = v + k * e;
      cam[axis] = goal[axis] + (e + c * dt) * decay;
      cam['v' + axis] = (v - k * c * dt) * decay;
    }
    if (before < LAND && remaining() < LAND) {
      Object.assign(cam, { x: goal.x, y: goal.y, w: goal.w, vx: 0, vy: 0, vw: 0 });
      goal = null;
    }
  }

  function remaining() {
    const dw = Math.abs(cam.w - goal.w);
    const px = Math.max(Math.abs(cam.x - goal.x) + (vw / 2) * dw, Math.abs(cam.y - goal.y) + (vh / 2) * dw);
    return (px / goal.w) * devicePixelRatio;
  }

  // A zoom step keeps the canvas point that is under the pointer in the view it starts from. From rest
  // x, y and w spring alike, so that point stays put all the way.
  function zoomTo(z, sx = 0, sy = 0) {
    const from = stepFrom();
    const w = 1 / z;
    if (Math.abs(w - from.w) < 1e-9) return;
    fly({ x: from.x + sx * (from.w - w), y: from.y + sy * (from.w - w), w });
    place = null;
  }

  function zoomBy(factor, sx, sy) {
    const from = 1 / heading().w;
    zoomTo(clamp(from * factor, Math.min(1 / overview().w / 2, from), Math.max(1, from)), sx, sy);
  }

  function startCoast(v) {
    const speed = Math.hypot(v.x, v.y);
    if (reduced || goal || speed < COAST_STOP) return;
    coast = { v, halfLife: FLING * 0.28 ** (1 - Math.min(speed / 2500, 1)) };
    schedule();
  }

  function stepCoast(dt) {
    const keep = 0.5 ** (dt / coast.halfLife);
    const travel = ((1 - keep) * coast.halfLife) / Math.LN2;
    cam.x += coast.v.x * travel * cam.w;
    cam.y += coast.v.y * travel * cam.w;
    coast.v = { x: coast.v.x * keep, y: coast.v.y * keep };
    if (Math.hypot(coast.v.x, coast.v.y) < COAST_STOP) coast = null;
  }

  // Screen px per second over the last 80 ms of movement.
  const tracker = {
    samples: [],
    reset() { this.samples = []; },
    push(dx, dy) { this.samples.push({ t: now(), dx, dy }); },
    velocity(end = now()) {
      const recent = this.samples.filter(s => s.t >= end - VELOCITY_WINDOW);
      if (recent.length < 2) return { x: 0, y: 0 };
      const span = Math.max(recent[recent.length - 1].t - recent[0].t, 8) / 1000;
      const sum = recent.slice(1).reduce((a, s) => ({ x: a.x + s.dx, y: a.y + s.dy }), { x: 0, y: 0 });
      return { x: sum.x / span, y: sum.y / span };
    },
  };

  function panBy(dx, dy) {
    place = null;
    setCamera(cam.x + dx * cam.w, cam.y + dy * cam.w, cam.w);
    tracker.push(dx, dy);
  }

  function zoomAt(sx, sy, factor, max) {
    const z = clamp(zoom() * factor, Math.min(1 / overview().w / 2, zoom()), Math.max(max, zoom()));
    const [ox, oy] = [sx - vw / 2, sy - vh / 2];
    place = null;
    setCamera(cam.x + ox * cam.w - ox / z, cam.y + oy * cam.w - oy / z, 1 / z);
  }

  const wheel = { last: 0, mouse: false, timer: 0, dropped: false };
  // In Chrome a notch has a wheelDelta of 120, at any browser zoom: 120 px on Linux, 33 px per set line on Windows.
  // A trackpad's wheelDelta is its px, or 3 times that in Firefox and on macOS; a pinch's is far more.
  function isNotch(e, mode) {
    if (mode === 1) return true;
    const [px, delta] = e.deltaY ? [e.deltaY, e.wheelDeltaY] : [e.deltaX, e.wheelDeltaX];
    if (!delta || (e.deltaX && e.deltaY) || Math.abs(px) * Math.min(1, devicePixelRatio) < 20) return false;
    const ratio = Math.abs(delta / px);
    if (ratio > 1.1) return ratio < 2.9;
    const steps = (px * devicePixelRatio) / 30;
    return ratio < 0.94 || px % 60 === 0 || Math.abs(steps - Math.round(steps)) < 0.002;
  }

  function onWheel(e) {
    if (!inCanvas() || covered() || (e.ctrlKey && magnified())) return;
    e.preventDefault();
    const mode = e.deltaMode; // read first: Firefox switches its units otherwise
    const unit = mode === 1 ? 16 : mode === 2 ? vh : 1;
    let [dx, dy] = [e.deltaX * unit, e.deltaY * unit];
    const fresh = now() - wheel.last > WHEEL_BURST_GAP;
    // A burst that began like a mouse and goes on like a trackpad is a trackpad.
    wheel.mouse = isNotch(e, mode) && (fresh || wheel.mouse);
    if (fresh) {
      wheel.dropped = false;
      tracker.reset();
    }
    wheel.last = now();
    if (wheel.dropped) return;
    // In notches, as systems differ in the px of one: 3 lines in Firefox, a wheelDelta of 120 elsewhere.
    if (wheel.mouse) [dx, dy] = mode === 1 ? [e.deltaX / 3, e.deltaY / 3] : [e.wheelDeltaX / -120, e.wheelDeltaY / -120];
    if (e.shiftKey && !e.ctrlKey && dx === 0) [dx, dy] = [dy, 0];
    if (wheel.mouse) return dx ? stepBy(dx, 0) : zoomBy(ZOOM_STEP ** -dy, e.clientX - vw / 2, e.clientY - vh / 2);
    if (e.ctrlKey) zoomAt(e.clientX, e.clientY, Math.exp(-clamp(dy, -50, 50) * 0.01), PINCH_MAX);
    else panBy(dx * WHEEL_PAN, dy * WHEEL_PAN);
    clearTimeout(wheel.timer);
    wheel.timer = setTimeout(() => {
      wheel.timer = 0;
      const v = tracker.velocity(wheel.last);
      if (!e.ctrlKey && Math.hypot(v.x, v.y) > COAST_MIN_WHEEL) startCoast({ x: v.x * WHEEL_DRIFT, y: v.y * WHEEL_DRIFT });
      schedule();
    }, WHEEL_SILENCE);
  }

  // A flight asked for during a trackpad pan wins: the rest of that burst, momentum events included, is ignored.
  function dropWheelBurst() {
    if (wheel.mouse || now() - wheel.last > WHEEL_BURST_GAP) return;
    clearTimeout(wheel.timer);
    wheel.timer = 0;
    wheel.dropped = true;
  }

  let gestureZoom = 1;
  function onGesture(e) {
    if (!inCanvas() || covered() || magnified()) return;
    e.preventDefault();
    // Safari on iPads sends these next to the pointer events, which pinch already.
    if (touches.size) return;
    halt();
    if (e.type === 'gesturestart') gestureZoom = zoom();
    else zoomAt(e.clientX, e.clientY, (gestureZoom * e.scale) / zoom(), PINCH_MAX);
  }

  let drag = null;
  let dragged = false;
  let topZ = 1;
  let pinch = null;
  const touches = new Map();
  // Direct input that holds the camera; the camera is at rest only once it lets go.
  const busy = () => !!(arrival || wheel.timer || touches.size || (drag && drag.kind === 'pan'));
  const holdsWindow = () => !!drag && drag.kind === 'window';

  function onPointerDown(e) {
    const touch = e.pointerType === 'touch';
    if (!inCanvas() || covered() || (touch && magnified())) return;
    if (touch && holdsWindow()) {
      if (!drag.touch) return;
      pinchInstead();
    }
    dragged = false;
    const win = e.target.closest('.win');
    if (win) raise(win);
    if (e.pointerType === 'mouse' && e.button !== 0) return;
    const grip = e.target.closest('.bar') || (zoomedOut() && e.pointerType !== 'touch');
    if (win && grip && !touches.size) return startWindowDrag(e, win);
    // A finger on the video works its controls.
    if (touch && e.target === clip) return;
    if (touch) return touchDown(e);
    if (win || e.target.closest('a, button, input, label')) return;
    e.preventDefault();
    halt();
    viewport.setPointerCapture(e.pointerId);
    drag = { kind: 'pan', id: e.pointerId, x: e.clientX, y: e.clientY };
    tracker.reset();
  }

  function onPointerMove(e) {
    if (touches.has(e.pointerId)) return touchMove(e);
    if (!drag || drag.id !== e.pointerId) return;
    // A release outside the browser window can go unreported.
    if (e.pointerType === 'mouse' && !e.buttons) return onPointerUp(e);
    if (drag.kind === 'window') return moveWindow(e);
    panBy(drag.x - e.clientX, drag.y - e.clientY);
    dragged = true;
    [drag.x, drag.y] = [e.clientX, e.clientY];
  }

  function onPointerUp(e) {
    if (touches.has(e.pointerId)) return touchUp(e);
    if (!drag || drag.id !== e.pointerId) return;
    if (drag.kind === 'pan' && e.type === 'pointerup') startCoast(tracker.velocity());
    endDrag();
    schedule();
  }

  function endDrag() {
    drag = null;
    root.classList.remove('dragging');
  }

  // A second finger makes a pinch of a title bar's drag, and the window stays where it has got to.
  function pinchInstead() {
    const { clientX: x, clientY: y } = drag.last || { clientX: drag.x0, clientY: drag.y0 };
    touches.set(drag.id, { x, y, x0: x, y0: y, panning: true });
    endDrag();
  }

  function touchDown(e) {
    halt();
    touches.set(e.pointerId, { x: e.clientX, y: e.clientY, x0: e.clientX, y0: e.clientY, panning: false });
    if (touches.size !== 2) return;
    for (const id of touches.keys()) viewport.setPointerCapture(id);
    pinch = fingers();
    dragged = true;
  }

  // The middle between two fingers, from the middle of the view, and how far apart they are.
  function fingers() {
    const [a, b] = [...touches.values()];
    return { x: (a.x + b.x - vw) / 2, y: (a.y + b.y - vh) / 2, dist: Math.hypot(a.x - b.x, a.y - b.y) };
  }

  function touchMove(e) {
    const t = touches.get(e.pointerId);
    const [px, py] = [t.x, t.y];
    [t.x, t.y] = [e.clientX, e.clientY];
    if (pinch && touches.size === 2) {
      const was = pinch;
      pinch = fingers();
      const w = clamp((cam.w * was.dist) / pinch.dist, 1 / PINCH_MAX, overview().w * 2);
      place = null;
      return setCamera(cam.x + was.x * cam.w - pinch.x * w, cam.y + was.y * cam.w - pinch.y * w, w);
    }
    if (!t.panning) {
      if (Math.hypot(t.x - t.x0, t.y - t.y0) < TOUCH_SLOP) return;
      t.panning = dragged = true;
      viewport.setPointerCapture(e.pointerId);
      tracker.reset();
    }
    // Every finger moves the camera, so they share the pan.
    panBy((px - t.x) / touches.size, (py - t.y) / touches.size);
  }

  function touchUp(e) {
    const t = touches.get(e.pointerId);
    touches.delete(e.pointerId);
    if (pinch) {
      pinch = touches.size === 2 ? fingers() : null;
      for (const other of touches.values()) other.panning = true;
      tracker.reset();
    } else if (t.panning && !touches.size && e.type === 'pointerup') startCoast(tracker.velocity());
    schedule();
  }

  // Keyboard activation (detail 0) always acts.
  function onClickCapture(e) {
    if (!inCanvas() || covered() || !e.detail) return;
    const win = e.target.closest('.win');
    const stop = win && stopFor(win);
    if (dragged || (stop && zoomedOut())) {
      e.preventDefault();
      e.stopPropagation();
      if (!dragged) flyToStop(stop);
      dragged = false;
    }
  }

  function raise(el) {
    if (el.style.zIndex !== String(topZ)) el.style.zIndex = ++topZ;
  }

  function putWindow(w, x, y) {
    Object.assign(w, { x, y });
    w.el.style.setProperty('--x', Math.round(x * 100) / 100);
    w.el.style.setProperty('--y', Math.round(y * 100) / 100);
  }

  function startWindowDrag(e, el) {
    e.preventDefault();
    halt();
    const w = windowOf(el);
    const group = clusterOf(w).map(o => ({ o, x: o.x, y: o.y }));
    const at = onCanvas(e);
    drag = { kind: 'window', id: e.pointerId, touch: e.pointerType === 'touch', w, x0: e.clientX, y0: e.clientY, start: { x: w.x, y: w.y }, grip: { x: at.x - w.x, y: at.y - w.y }, group, snap: { x: null, y: null } };
  }

  const onCanvas = p => ({ x: cam.x + (p.clientX - vw / 2) * cam.w, y: cam.y + (p.clientY - vh / 2) * cam.w });

  function moveWindow(e) {
    if (!dragged) {
      const slop = e.pointerType === 'touch' ? TOUCH_SLOP : 2;
      if (Math.abs(e.clientX - drag.x0) + Math.abs(e.clientY - drag.y0) <= slop) return;
      dragged = true;
      // Not from the press on: the click of a captured pointer goes to the viewport instead of the window.
      viewport.setPointerCapture(e.pointerId);
      root.classList.add('dragging');
    }
    drag.last = { clientX: e.clientX, clientY: e.clientY, pointerType: e.pointerType, shiftKey: e.shiftKey };
    placeDragged();
    schedule();
  }

  // The view can move a resting pointer's window, so Shift counts from the key, not from the next move.
  function onShift(e) {
    if (e.key !== 'Shift' || !holdsWindow() || !dragged) return;
    drag.last.shiftKey = e.shiftKey;
    schedule();
  }

  // Escape lets go of the window where it is, and the click of the release does nothing.
  function dropWindow() {
    endDrag();
    dragged = true;
  }

  // Keeps the grabbed point under the pointer while the view moves. In the edge zone nothing snaps, as in driftwm:
  // the windows sliding past would catch it, and the snap state starts fresh when the pointer leaves.
  function placeDragged() {
    const { w, start, snap, group, last: e } = drag;
    const carried = e.shiftKey ? group.map(g => g.o) : [w];
    const others = windows.filter(o => !carried.includes(o));
    const at = onCanvas(e);
    const [nx, ny] = [at.x - drag.grip.x, at.y - drag.grip.y];
    const panning = !goal && edgeDepths().some(Boolean);
    if (panning) snap.x = snap.y = null;
    const x = panning ? nx : snapAxis(snap, 'x', nx, { ...w, y: ny }, others);
    const y = panning ? ny : snapAxis(snap, 'y', ny, { ...w, x }, others);
    putWindow(w, x, y);
    if (e.shiftKey) for (const g of group) if (g.o !== w) putWindow(g.o, g.x + x - start.x, g.y + y - start.y);
  }

  // How far the pointer is into each side's zone: 0 at its start, 1 at the edge.
  function edgeDepths() {
    const { clientX: x, clientY: y, pointerType } = drag.last;
    const zone = EDGE[pointerType] || EDGE.mouse;
    return [x, vw - x, y, vh - y].map(distance => Math.max(0, 1 - distance / zone));
  }

  // driftwm's edge pan: from 0 where the zone begins to 1800 screen px per second at the edge and beyond it, and no
  // faster in a corner.
  function edgePan(dt) {
    const [left, right, top, bottom] = edgeDepths();
    const deepest = Math.min(1, Math.max(left, right, top, bottom));
    if (!deepest) return false;
    const speed = (4 + 6 * deepest ** 2) * 180;
    const [vx, vy] = [(right - left) * speed, (bottom - top) * speed];
    const step = Math.min(1, speed / Math.hypot(vx, vy)) * dt * cam.w;
    cam.x += vx * step;
    cam.y += vy * step;
    place = null;
    return true;
  }

  // driftwm's drag snap: caught within 24 screen px, let go 32 px past the snap or back past where it
  // caught, then not caught again on that line until the window moves off it.
  function snapAxis(snap, axis, natural, w, others) {
    const held = snap[axis];
    if (held && held.at !== undefined) {
      const ahead = held.at > held.caught;
      const back = ahead ? held.caught - natural : natural - held.caught;
      const past = ahead ? natural - held.at : held.at - natural;
      if (back < SNAP_BREAK * cam.w && past < SNAP_BREAK * cam.w) return held.at;
      snap[axis] = { cooling: held.at };
      return natural;
    }
    if (held && Math.abs(natural - held.cooling) <= SNAP_CATCH * cam.w) return natural;
    const at = nearestSnap(axis, natural, w, others);
    snap[axis] = at === null ? null : { at, caught: natural };
    return at === null ? natural : at;
  }

  // Facing edges a gap apart against windows beside it; same edges against windows just past its side.
  function nearestSnap(axis, natural, w, others) {
    const [pos, size, cross, crossSize] = axis === 'x' ? ['x', 'w', 'y', 'h'] : ['y', 'h', 'x', 'w'];
    const reach = SNAP_CATCH * cam.w;
    const [lo, hi] = [w[cross], w[cross] + w[crossSize]];
    let best = null;
    let bestDist = reach;
    for (const o of others) {
      const [oLo, oHi, start, end] = [o[cross], o[cross] + o[crossSize], o[pos], o[pos] + o[size]];
      const beside = hi > oLo && oHi > lo;
      const nearby = !beside && Math.max(oLo - hi, lo - oHi) < GAP + reach;
      const candidates = beside
        ? [[start - GAP - w[size], natural + w[size] - start], [end + GAP, natural - end]]
        : nearby ? [[start, natural - start], [end - w[size], natural + w[size] - end]] : [];
      for (const [at, dist] of candidates) if (Math.abs(dist) < bestDist) [best, bestDist] = [at, Math.abs(dist)];
    }
    return best;
  }

  // Windows that share a side exactly one gap apart, followed from window to window.
  function clusterOf(w) {
    const group = [w];
    for (let i = 0; i < group.length; i++) for (const o of windows) if (!group.includes(o) && sideBySide(group[i], o)) group.push(o);
    return group;
  }

  function sideBySide(a, b) {
    const gapOf = (from, to) => Math.abs(to - from - GAP) <= 1;
    const rows = a.y < b.y + b.h && b.y < a.y + a.h;
    const columns = a.x < b.x + b.w && b.x < a.x + a.w;
    return (rows && (gapOf(a.x + a.w, b.x) || gapOf(b.x + b.w, a.x))) || (columns && (gapOf(a.y + a.h, b.y) || gapOf(b.y + b.h, a.y)));
  }

  function suspend(el) {
    const standIn = document.createElement('button');
    standIn.type = 'button';
    standIn.className = 'restore canvas-only';
    standIn.textContent = windowOf(el).name;
    standIn.setAttribute('aria-label', `Open ${windowOf(el).name} again`);
    standIn.addEventListener('click', () => {
      el.classList.remove('suspended');
      standIn.remove();
      focusQuietly(el.querySelector('.close'));
    });
    el.classList.add('suspended');
    if (el === video) clip.pause();
    el.append(standIn);
    focusQuietly(standIn);
  }

  // driftwm's search, from the middle of the place the camera is at or heading to, else of the stop under where it is
  // heading, else from that point: a 90 degree cone, scored by distance squared over the forward distance. A window
  // over the starting point, like the video at home, counts by its middle.
  function nextStop(dir) {
    const at = heading();
    const off = s => Math.hypot(middle(s.rect()).x - at.x, middle(s.rect()).y - at.y);
    const under = [homeStop, ...stops].filter(s => contains(s.rect(), at)).sort((a, b) => off(a) - off(b))[0];
    const here = place && place.rect ? place : under;
    const from = here ? middle(here.rect()) : at;
    const [ux, uy] = DIRS[dir];
    let best = null;
    let bestScore = Infinity;
    for (const stop of stops) {
      if (stop === here) continue;
      const r = stop.rect();
      const to = contains(r, from) ? middle(r) : { x: clamp(from.x, r.x, r.x + r.w), y: clamp(from.y, r.y, r.y + r.h) };
      const [dx, dy] = [to.x - from.x, to.y - from.y];
      const forward = dx * ux + dy * uy;
      const score = (dx * dx + dy * dy) / forward;
      if (forward > 0 && Math.abs(dx * uy - dy * ux) <= forward && score < bestScore) [best, bestScore] = [stop, score];
    }
    return best;
  }

  // A place (a stop or ALL) or an exact view.
  function goTo(to) {
    fly(to.view ? to.view() : to);
    place = to.view ? to : null;
    setHash(hashOf(place));
  }

  function flyToStop(stop) {
    goTo(stop);
    focusQuietly(stop.el);
  }

  function focusQuietly(el) {
    quietFocus = true;
    el.focus({ preventScroll: true });
    quietFocus = false;
  }

  function go(dir) {
    const stop = nextStop(dir);
    if (stop) flyToStop(stop);
  }

  // A and W remember the place to go back to, or the exact view when there is none.
  function toggleView(kind) {
    const dest = kind === 'home' ? homeStop : ALL;
    if (back && back.kind === kind && place === dest) {
      const { to, focus } = back;
      back = null;
      goTo(to);
      return focusQuietly(focus);
    }
    back = { kind, to: place || heading(), focus: document.activeElement };
    goTo(dest);
    // Otherwise the next Tab would continue from a window far away.
    if (kind === 'home') focusQuietly(hero);
  }

  function goHome() {
    if (place !== homeStop) toggleView('home');
  }

  // A typed hash, Back or Forward. setHash replaces the entry, which fires no hashchange.
  function onHashChange() {
    if (!inCanvas()) return;
    const stop = stopById(location.hash.slice(1));
    if (stop) return flyToStop(stop);
    goHome();
    setHash('');
  }

  function setHash(id) {
    try {
      history.replaceState(null, '', id ? '#' + id : location.pathname + location.search);
    } catch (e) {
      // Some browsers refuse replaceState on file://; the hash is only a convenience.
    }
  }

  const ACTIONS = {
    'home-toggle': () => toggleView('home'),
    all: () => toggleView('all'),
    out: () => zoomBy(1 / ZOOM_STEP),
    in: () => zoomBy(ZOOM_STEP),
    reset: () => zoomTo(1),
    half: () => zoomTo(0.5),
  };

  function stepBy(dx, dy) {
    const from = stepFrom();
    fly({ x: from.x + dx * STEP * from.w, y: from.y + dy * STEP * from.w, w: from.w });
    place = null;
  }

  function keyAction(e) {
    const { key } = e;
    const dir = ARROWS[key];
    if (dir) return e.shiftKey ? () => stepBy(...DIRS[dir]) : () => go(dir);
    if (key === '+' || key === '=') return ACTIONS.in;
    if (key === '-' || key === '_') return ACTIONS.out;
    if (key === '0') return ACTIONS.reset;
    if (key === 'w' || key === 'W') return ACTIONS.all;
    if (key === 'a' || key === 'A') return ACTIONS['home-toggle'];
    if (key === 'Home' || key === 'Escape') return goHome;
    if (/^[1-4]$/.test(key)) return () => flyToStop(stopById(BOOKMARKS[key - 1]));
    return null;
  }

  function onKeyDown(e) {
    if (!inCanvas() || covered() || e.ctrlKey || e.altKey || e.metaKey || e.defaultPrevented) return;
    if (e.target.closest('input:not([type=radio]), textarea, select, [contenteditable], video')) return;
    if (ARROWS[e.key] && e.target.closest('[role=tablist], input[type=radio]')) return;
    const action = e.key === 'Escape' && holdsWindow() ? dropWindow : keyAction(e);
    if (!action) return;
    e.preventDefault();
    action();
  }

  // Keyboard focus that enters another window takes the camera to that window's place.
  function onFocusIn(e) {
    const el = e.target;
    // Firefox does not scroll to an element that is partly visible, even when the top bar covers the rest.
    if (!inCanvas() && !quietFocus && el.matches(':focus-visible')) return el.scrollIntoView({ block: 'nearest' });
    if (!inCanvas() || !world.contains(el)) return;
    const win = el.closest('.win');
    if (win) raise(win);
    const stop = stopFor(el);
    if (quietFocus || !stop || !el.matches(':focus-visible')) return;
    if (!place || place.el !== stop.el) goTo(stop);
    // A swatch's radio button is a hidden dot in its label.
    reveal(el.closest('label') || el, win ? [win, windowOf(win)] : [hero, heroFrame]);
  }

  // A window larger than the screen is seen in part: the view moves as far as shows the element with the focus, its
  // start first. The element is measured inside its window, as the camera may be a frame ahead of the page.
  function reveal(el, [box, frame]) {
    const [r, b, to] = [el.getBoundingClientRect(), box.getBoundingClientRect(), heading()];
    const k = frame.w / b.width;
    const shift = (lo, hi, at, room) => Math.min(lo - (at - room), Math.max(0, hi - (at + room)));
    const dx = shift(frame.x + (r.left - b.left) * k, frame.x + (r.right - b.left) * k, to.x, (vw / 2 - marginX()) * to.w);
    const dy = shift(frame.y + (r.top - b.top) * k, frame.y + (r.bottom - b.top) * k, to.y, (vh / 2 - MARGIN_Y) * to.w);
    if (dx || dy) fly({ x: to.x + dx, y: to.y + dy, w: to.w });
  }

  // All the things to try, or the first of them where all would be too small to read.
  function groupView() {
    const first = windowOf(document.getElementById('move'));
    const all = fitView(union(clusterOf(first)), 0);
    return 1 / all.w < 0.75 ? fitView(first) : all;
  }

  // "Try it here" opens the canvas from the page as well. A click with a modifier key is the browser's: a new tab.
  function onLinkClick(e) {
    const link = e.target.closest('a[href^="#"]');
    const tries = link && link.matches('.try');
    if (!link || !(inCanvas() || tries) || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    if (!inCanvas()) switchMode();
    const stop = stopById(link.getAttribute('href').slice(1));
    if (!stop) return goHome();
    flyToStop(tries ? { ...stop, view: groupView } : stop);
  }

  // The button saves the choice; "Try it here" and a window that grows past a phone's size switch without it.
  function switchMode(save) {
    const toCanvas = !inCanvas();
    const stop = toCanvas ? pageStop : stopAtCentre();
    const focused = document.activeElement;
    setHash(hashOf(stop));
    if (save) chooseView(toCanvas ? 'canvas' : 'page');
    halt();
    endDrag();
    pinch = null;
    touches.clear();
    root.classList.toggle('canvas', toCanvas);
    if (ground.active) sizeGround();
    showMode();
    if (toCanvas) {
      fitInstall();
      [applied, shownZoom] = ['', 0];
      jump(stop.view());
      place = stop;
    } else {
      applied = world.style.transform = '';
      pageStop = stop;
      if (stop === homeStop) scrollTo(0, 0);
      else stop.el.scrollIntoView({ block: 'start' });
    }
    if (!focused.getClientRects().length || getComputedStyle(focused).visibility === 'hidden') focusQuietly(stop.el);
    syncGround();
  }

  // The window at the top of the page view, kept while scrolling: by a resize event the page has already reflowed.
  let pageStop = homeStop;
  function onScroll() {
    if (inCanvas()) return;
    pageStop = stopInPage();
    schedule();
  }

  // A brings you home on the canvas only.
  const brand = document.querySelector('.brand');
  function showMode() {
    brand.title = inCanvas() ? 'Home (A)' : '';
    // The canvas never scrolls, so a reload there has no scroll position worth restoring; the page keeps its own.
    history.scrollRestoration = inCanvas() ? 'manual' : 'auto';
  }

  function stopInPage() {
    // The window the hash names wins beside another one, and at the page's end, where it can't reach the top.
    const marked = stopById(location.hash.slice(1));
    const r = marked && marked.el.getBoundingClientRect();
    const atEnd = scrollY + vh >= root.scrollHeight - 1;
    if (r && r.bottom > 120 && r.top < (atEnd ? vh : 120)) return marked;
    const first = [hero, ...windows.map(w => w.el)].find(el => el.getBoundingClientRect().bottom > 120);
    return first ? stopFor(first) : homeStop;
  }

  function stopAtCentre() {
    if (place && place.rect) return place;
    const at = heading();
    const distance = r => Math.hypot(at.x - clamp(at.x, r.x, r.x + r.w), at.y - clamp(at.y, r.y, r.y + r.h));
    return [homeStop, ...stops].reduce((a, b) => (distance(b.rect()) < distance(a.rect()) ? b : a));
  }

  const ground = { el: document.getElementById('ground'), gl: null, ext: null, active: null, pending: null, drawn: '', w: 0, h: 0, from: -Infinity };
  let picked = document.querySelector('.swatch input:checked');

  function syncGround() {
    // The webgl class goes once WebGL fails, so a failed context is not asked for again.
    if (!root.classList.contains('webgl') || (!ground.gl && !initGround())) return;
    const wanted = ground.pending || ground.active;
    if (!wanted || wanted.input !== picked) ground.pending = makeProgram(ground.gl, ground.ext, picked);
    if (ground.active && ground.active.input === picked) setTone(picked);
    ground.drawn = '';
    schedule();
  }

  function setTone(input) {
    const tone = input && input.dataset.ground;
    if (tone) root.dataset.ground = tone;
    else delete root.dataset.ground;
  }

  function initGround() {
    const gl = ground.el.getContext('webgl', { antialias: false, depth: false, stencil: false });
    if (!gl) return root.classList.remove('webgl'), false;
    fullScreenTriangle(gl);
    Object.assign(ground, { gl, ext: gl.getExtension('KHR_parallel_shader_compile') });
    return true;
  }

  function fullScreenTriangle(gl) {
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
  }

  function makeProgram(gl, ext, input) {
    const program = gl.createProgram();
    for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, SHADERS[input.value]]]) {
      const shader = gl.createShader(type);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.bindAttribLocation(program, 0, 'a_pos');
    gl.linkProgram(program);
    const scale = input.dataset.scale ? Number(input.dataset.scale) : Math.min(devicePixelRatio, 2);
    return { input, program, scale, moves: input.hasAttribute('data-moves') };
  }

  // With KHR_parallel_shader_compile the link finishes in the background; asking for its status early would block.
  function linked(gl, ext, p) {
    if (ext && !gl.getProgramParameter(p.program, ext.COMPLETION_STATUS_KHR)) return null;
    if (!gl.getProgramParameter(p.program, gl.LINK_STATUS)) return false;
    const at = name => gl.getUniformLocation(p.program, name);
    p.uniforms = { size: at('size'), camera: at('u_camera'), time: at('u_time'), zoom: at('u_zoom') };
    return true;
  }

  function render(gl, p, w, h, view, time) {
    gl.useProgram(p.program);
    gl.uniform2f(p.uniforms.size, w * view.w, h * view.w);
    gl.uniform2f(p.uniforms.camera, view.x - (w / 2) * view.w, view.y - (h / 2) * view.w);
    gl.uniform1f(p.uniforms.time, time);
    gl.uniform1f(p.uniforms.zoom, 1 / view.w);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  // One px of the page is one px of the wallpaper, with the canvas's 0 0 in the middle of the first screen, as in the
  // still. It moves by whole dots of the grids, so a picture that comes a frame late shows the same dots.
  function pageView() {
    const spare = vh / 4;
    const top = scrollY - ground.from;
    if (top < spare || top + vh > ground.h - spare) {
      ground.from = Math.round((scrollY + (vh - ground.h) / 2) / DOTS) * DOTS;
      // From the top of .ground, which starts half a window above the page.
      ground.el.style.setProperty('--from', ground.from + ground.h / 4 + 'px');
    }
    return { x: 0, y: ground.from + ground.h / 4, w: 1 };
  }

  const animates = p => !!p && p.moves && !reduced && !covered();

  function drawGround(time) {
    const { gl, pending } = ground;
    if (pending) {
      const done = linked(gl, ground.ext, pending);
      if (done) {
        ground.active = pending;
        root.classList.add('drawn');
        sizeGround();
        setTone(pending.input);
      }
      if (done !== null) ground.pending = null;
    }
    const p = ground.active;
    if (!p) return;
    const view = inCanvas() ? cam : pageView();
    const animate = animates(p);
    const key = `${view.x} ${view.y} ${view.w} ${p.input.value}`;
    if (!animate && key === ground.drawn) return;
    ground.drawn = key;
    render(gl, p, ground.w, ground.h, view, animate ? time / 1000 : 0);
  }

  function sizeGround() {
    const { el, gl, active } = ground;
    [ground.w, ground.h] = [el.clientWidth, el.clientHeight];
    const [w, h] = [ground.w, ground.h].map(px => Math.round(px * active.scale));
    // A phone resizes the window whenever its address bar comes or goes.
    if (w === el.width && h === el.height) return;
    [el.width, el.height] = [w, h];
    gl.viewport(0, 0, w, h);
    ground.drawn = '';
    ground.from = -Infinity;
  }

  // Until WebGL draws, or without it, the still follows the camera.
  function cssGround() {
    const z = zoom();
    ground.el.style.setProperty('--z', z);
    ground.el.style.setProperty('--tx', vw / 2 - cam.x * z + 'px');
    ground.el.style.setProperty('--ty', vh / 2 - cam.y * z + 'px');
  }

  // Swatch pictures: one per idle moment while the camera rests, in a small second context dropped afterwards.
  let swatchesStarted = false;
  function startSwatches() {
    if (swatchesStarted || !root.classList.contains('webgl')) return;
    swatchesStarted = true;
    const idle = f => (window.requestIdleCallback ? requestIdleCallback(f, { timeout: 3000 }) : setTimeout(f, 120));
    const inputs = [...document.querySelectorAll('.swatch input')];
    let canvas = document.createElement('canvas');
    let gl = canvas.getContext('webgl', { antialias: false, depth: false, stencil: false });
    if (!gl) return root.classList.remove('webgl');
    fullScreenTriangle(gl);
    const ext = gl.getExtension('KHR_parallel_shader_compile');
    let i = 0;
    let p = null;
    const step = () => {
      if (goal || coast || busy() || drag) return idle(step);
      p = p || makeProgram(gl, ext, inputs[i]);
      const done = linked(gl, ext, p);
      if (done) paintSwatch(gl, canvas, p);
      if (done !== null) [p, i] = [null, i + 1];
      if (i < inputs.length) return idle(step);
      canvas.width = canvas.height = 0;
      canvas = gl = null;
    };
    idle(step);
  }

  function paintSwatch(gl, canvas, p) {
    const [x, y, z, t] = p.input.dataset.view.split(' ').map(Number);
    const scale = Math.min(devicePixelRatio, 2);
    canvas.width = SWATCH.w * scale;
    canvas.height = SWATCH.h * scale;
    gl.viewport(0, 0, canvas.width, canvas.height);
    render(gl, p, SWATCH.w, SWATCH.h, { x, y, w: 1 / z }, t);
    const out = p.input.nextElementSibling;
    [out.width, out.height] = [canvas.width, canvas.height];
    out.getContext('2d').drawImage(canvas, 0, 0);
  }

  function setUpTabs() {
    const list = document.querySelector('[role=tablist]');
    const tabs = [...list.querySelectorAll('[role=tab]')];
    const select = (tab, focus) => {
      for (const t of tabs) {
        t.setAttribute('aria-selected', t === tab);
        t.tabIndex = t === tab ? 0 : -1;
        document.getElementById(t.getAttribute('aria-controls')).classList.toggle('shown', t === tab);
      }
      if (focus) tab.focus();
      if (inCanvas()) {
        fitInstall();
        keepInstallInView();
      }
    };
    list.addEventListener('click', e => {
      const tab = e.target.closest('[role=tab]');
      if (tab) select(tab);
    });
    list.addEventListener('keydown', e => {
      const i = tabs.indexOf(document.activeElement);
      const to = { ArrowRight: i + 1, ArrowLeft: i - 1, Home: 0, End: tabs.length - 1 }[e.key];
      if (to === undefined) return;
      e.preventDefault();
      select(tabs[(to + tabs.length) % tabs.length], true);
    });
  }

  // The ratio of the two widths takes the world's scale out; a hundredth of a px absorbs float noise.
  function fitInstall() {
    const { el } = install;
    el.style.height = 'auto';
    const r = el.getBoundingClientRect();
    install.h = Math.ceil((r.height * el.offsetWidth) / r.width - 0.01);
    el.style.height = '';
    el.style.setProperty('--h', install.h);
  }

  function keepInstallInView() {
    const at = heading();
    const over = (install.y + install.h - at.y) / at.w - (vh / 2 - MARGIN_Y);
    if (over <= 0) return;
    const stop = stopById('install');
    if (install.h / at.w > vh - 2 * MARGIN_Y) return goTo(stop);
    fly({ ...at, y: at.y + over * at.w });
    if (place !== stop) place = null;
  }

  async function copy(button) {
    const code = button.parentElement.querySelector('code');
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = 'Copied';
    } catch (e) {
      getSelection().selectAllChildren(code);
      button.textContent = 'Select and copy';
    }
    setTimeout(() => (button.textContent = 'Copy'), 2000);
  }

  function onButton(e) {
    const button = e.target.closest('button');
    if (!button) return;
    const kind = ['switch', 'copy', 'close'].find(k => button.classList.contains(k));
    if (kind === 'switch') return switchMode(true);
    if (kind === 'copy') return copy(button);
    if (kind === 'close') return suspend(button.closest('.win'));
    const action = ACTIONS[button.dataset.act];
    if (action) action();
  }

  // The video loads on the first play. While it has the focus the keys are its own: the browser knows Space and the
  // arrows, F and M come from here.
  function setUpVideo() {
    const [play, failed] = [video.querySelector('.play'), video.querySelector('.failed .tag')];
    play.addEventListener('click', () => {
      // After a failure the search for a source starts again.
      if (!failed.hidden) clip.load();
      failed.hidden = true;
      clip.classList.add('on');
      focusQuietly(clip);
      // A pause before the first picture rejects this. A clip that can't load is the last source's error instead.
      clip.play().catch(() => {});
    });
    clip.querySelector('source:last-child').addEventListener('error', () => {
      clip.classList.remove('on');
      failed.hidden = false;
      focusQuietly(play);
    });
    clip.addEventListener('keydown', e => {
      if (e.ctrlKey || e.altKey || e.metaKey) return;
      const key = e.key.toLowerCase();
      if (key === 'm') clip.muted = !clip.muted;
      else if (key === 'f' && document.fullscreenEnabled) toggleFullscreen();
      else return;
      e.preventDefault();
    });
  }

  // A frame that embeds the page may refuse.
  function toggleFullscreen() {
    if (document.fullscreenElement) document.exitFullscreen();
    else clip.requestFullscreen().catch(() => {});
  }

  let settled = 0;
  // At rest the camera keeps its place in the new size; a flight keeps its speed and lands there. Behind a fullscreen
  // video the view waits for the window's own size.
  function onResize() {
    if (covered()) return;
    [vw, vh, applied] = [innerWidth, innerHeight, ''];
    root.style.setProperty('--sky', homeView().sky + 'px');
    clearTimeout(settled);
    settled = setTimeout(() => wantsCanvas() && !inCanvas() && !covered() && switchMode(), SETTLE);
    if (ground.active) sizeGround();
    if (place && inCanvas()) Object.assign(goal || cam, place.view());
    schedule();
  }

  function arrive() {
    try {
      sessionStorage.setItem('driftwm-arrived', '1');
    } catch (e) {
      // Without storage the arrival plays on every load.
    }
    const home = homeView();
    jump({ ...home, w: home.w * 2 });
    place = homeStop;
    const begin = () => {
      if (!arrival) return;
      stopArrival();
      fly(homeView(), ARRIVAL_K);
    };
    arrival = setTimeout(begin, 500);
    // Fonts load once something is laid out with them.
    void document.body.offsetWidth;
    document.fonts.ready.then(begin);
  }

  function start() {
    // The shaders come from wallpapers.js, which may not have loaded.
    if (typeof SHADERS !== 'object') root.classList.remove('webgl');
    // Before the frames are read: without WebGL the Wallpapers window is lower.
    syncGround();
    windows = [...document.querySelectorAll('.win')].map(el => ({ el, name: el.dataset.name || el.querySelector('h2').textContent, ...frameOf(el) }));
    install = windowOf(document.getElementById('install'));
    // The video is a picture: it is shown whole however small.
    stops = windows.map(w => ({ el: w.el, rect: () => w, view: () => fitView(w, w.el.id === 'video' ? 0 : READABLE) }));
    setUpTabs();
    setUpVideo();
    document.addEventListener('click', onButton);
    document.addEventListener('click', onLinkClick);
    viewport.addEventListener('click', onClickCapture, true);
    document.querySelector('.swatches').addEventListener('change', e => {
      picked = e.target;
      syncGround();
    });
    // Going back to the page, the browser restores the picked wallpaper after this script has read it.
    addEventListener('pageshow', () => {
      picked = document.querySelector('.swatch input:checked');
      syncGround();
    });
    addEventListener('wheel', onWheel, { passive: false });
    if (window.visualViewport) visualViewport.addEventListener('resize', showMagnified);
    showMagnified();
    addEventListener('gesturestart', onGesture);
    addEventListener('gesturechange', onGesture);
    viewport.addEventListener('pointerdown', onPointerDown);
    addEventListener('pointermove', onPointerMove);
    addEventListener('pointerup', onPointerUp);
    addEventListener('pointercancel', onPointerUp);
    document.addEventListener('keydown', onKeyDown);
    addEventListener('keydown', onShift);
    addEventListener('keyup', onShift);
    // A release that goes unreported, as after a switch to another program, must not leave the view moving.
    addEventListener('blur', () => holdsWindow() && endDrag());
    document.addEventListener('focusin', onFocusIn);
    addEventListener('resize', onResize);
    // Behind the video nothing is held. At its end the resize event may have come first, while it still covered.
    document.addEventListener('fullscreenchange', () => {
      if (!covered()) return onResize();
      endDrag();
      pinch = null;
      touches.clear();
    });
    addEventListener('scroll', onScroll, { passive: true });
    addEventListener('hashchange', onHashChange);
    const target = stopById(location.hash.slice(1));
    if (!inCanvas()) {
      // A reload that leaves the canvas starts in the page, at the window in its address. The browser reads
      // scrollRestoration after the load, so it keeps the canvas's value until then to skip restoring the scroll.
      if (history.scrollRestoration === 'manual') {
        if (target) target.el.scrollIntoView({ block: 'start' });
        addEventListener('load', () => setTimeout(showMode));
      }
      return startSwatches();
    }
    showMode();
    if (target) {
      jump(target.view());
      place = target;
    } else if (root.hasAttribute('data-arrive')) arrive();
    else {
      jump(homeView());
      place = homeStop;
      setHash('');
    }
    root.removeAttribute('data-arrive');
    root.classList.remove('placing');
    // The browser's own focus on the target misses at times, as the world was hidden.
    if (target) focusQuietly(target.el);
  }

  try {
    start();
  } catch (error) {
    root.classList.remove('js', 'canvas', 'webgl');
    setTimeout(() => {
      throw error;
    });
  }
})();
