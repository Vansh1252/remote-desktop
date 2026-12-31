// Apply the saved theme before first paint (React re-applies it and follows system changes). A file of its own, so the
// page's security policy can forbid inline scripts.
try {
  var t = JSON.parse(localStorage.getItem('remotedesk.settings') || '{}').theme || 'dark';
  if (t === 'system') t = matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
  document.documentElement.dataset.theme = t;
} catch (e) {}
