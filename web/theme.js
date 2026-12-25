'use strict';
// Se carga antes que la página para aplicar el tema guardado sin parpadeo.
try {
  const theme = localStorage.getItem('theme');
  if (theme === 'light' || theme === 'dark') document.documentElement.dataset.theme = theme;
} catch {}
