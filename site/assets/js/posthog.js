(() => {
  // PostHog page analytics for the public site, held in memory only: no
  // cookies, no localStorage, no session recording, no autocapture, and the
  // project discards client IP addresses. Settings come from this script
  // tag's data- attributes, which the analytics partial writes only in
  // production builds with a project key set.
  const tag = document.currentScript;
  const cfg = tag && tag.dataset;
  if (!cfg || !cfg.key || !cfg.host || !cfg.assets) return;

  // Send URLs as origin + path only, so a query string or fragment never
  // leaves the page.
  function cleanUrl(value) {
    if (typeof value !== 'string') return value;
    const cut = value.search(/[?#]/);
    return cut < 0 ? value : value.slice(0, cut);
  }
  function cleanProps(props) {
    if (!props || typeof props !== 'object') return;
    for (const key of Object.keys(props)) {
      const lower = key.toLowerCase();
      if (lower.includes('url') || lower.includes('referrer')) {
        props[key] = cleanUrl(props[key]);
      }
    }
  }
  function beforeSend(event) {
    if (!event) return event;
    cleanProps(event.properties);
    cleanProps(event.$set);
    cleanProps(event.$set_once);
    return event;
  }

  function track(name, props) {
    const posthog = window.posthog;
    if (!posthog || !posthog.__loaded) return;
    try {
      posthog.capture(name, Object.assign({ page: location.pathname }, props));
    } catch (_) {}
  }

  // The two actions that show someone getting started: copying an install
  // command, and following a link to the CLI's source or releases. Only the
  // install method is sent, never the copied text.
  document.addEventListener('copy', () => {
    const selection = document.getSelection();
    if (!selection || selection.isCollapsed) return;
    const node = selection.anchorNode;
    const element = node && (node.nodeType === 1 ? node : node.parentElement);
    if (!element || !element.closest('pre, code')) return;
    const text = selection.toString();
    let method = null;
    if (/cargo install deliveryboy/.test(text)) method = 'cargo';
    else if (/brew install [\w/-]*deliveryboy/.test(text)) method = 'homebrew';
    else if (/deliveryboy-[^\s']*windows[^\s']*\.zip/.test(text)) method = 'windows-zip';
    if (method) track('install_command_copied', { method });
  });

  document.addEventListener('click', (event) => {
    const link = event.target && event.target.closest && event.target.closest('a[href]');
    if (!link) return;
    let url;
    try {
      url = new URL(link.href, location.href);
    } catch (_) {
      return;
    }
    if (url.hostname !== 'github.com') return;
    if (!/^\/serenitysoftware\/deliveryboy(\/|$)/i.test(url.pathname)) return;
    track('cli_source_clicked', { target: url.pathname });
  });

  const script = document.createElement('script');
  script.async = true;
  script.crossOrigin = 'anonymous';
  script.src = cfg.assets + '/static/array.js';
  script.onload = () => {
    const posthog = window.posthog;
    if (!posthog || typeof posthog.init !== 'function') return;
    try {
      posthog.init(cfg.key, {
        api_host: cfg.host,
        persistence: 'memory',
        person_profiles: 'identified_only',
        autocapture: false,
        capture_pageview: true,
        capture_pageleave: true,
        disable_session_recording: true,
        disable_surveys: true,
        before_send: beforeSend,
      });
    } catch (_) {}
  };
  document.head.appendChild(script);
})();
