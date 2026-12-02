(function () {
  'use strict';

  var rootId = 'ponta-demo';
  var g = window.gsap;
  if (!g) {
    return;
  }

  window.__timelines = window.__timelines || {};

  var tl = g.timeline({ paused: true });
  tl.fromTo(
    '#ponta-badge',
    { opacity: 0, y: -24 },
    { opacity: 1, y: 0, duration: 0.8, ease: 'power2.out' },
    0
  );
  tl.fromTo(
    '#ponta-mark',
    { opacity: 0, scale: 0.82 },
    { opacity: 1, scale: 1, duration: 1, ease: 'power2.out' },
    0.1
  );
  tl.fromTo(
    '#hf-title',
    { opacity: 0, y: 28 },
    { opacity: 1, y: 0, duration: 1, ease: 'power2.out' },
    0.35
  );
  tl.fromTo(
    '#ponta-subtitle',
    { opacity: 0, y: 20 },
    { opacity: 1, y: 0, duration: 1, ease: 'power2.out' },
    0.65
  );
  tl.fromTo(
    '#ponta-bar-fill',
    { scaleX: 0 },
    { scaleX: 1, duration: 5, ease: 'none' },
    0
  );

  window.__timelines[rootId] = tl;
})();
