(() => {
  const buttons = document.querySelectorAll('[data-copy-code]');
  let pending = false;
  for (const button of buttons) {
    const block = button.closest('.code-block');
    const code = block?.querySelector('pre code');
    if (!code) continue;

    const badge = button.querySelector('[data-copy-badge]');
    const status = document.createElement('p');
    status.className = 'copy-status';
    status.setAttribute('aria-live', 'polite');
    status.setAttribute('aria-atomic', 'true');
    block.append(status);
    button.hidden = false;

    let resetTimer;
    button.addEventListener('click', async () => {
      if (pending) return;
      clearTimeout(resetTimer);
      pending = true;
      for (const control of buttons) control.setAttribute('aria-disabled', 'true');
      status.textContent = '';
      try {
        await navigator.clipboard.writeText(code.textContent);
        if (badge) badge.textContent = 'Copied ✓';
        status.textContent = 'Copied to clipboard.';
      } catch {
        if (badge) badge.textContent = 'Copy failed';
        status.textContent = 'Select the text and copy it manually.';
      } finally {
        pending = false;
        for (const control of buttons) control.removeAttribute('aria-disabled');
        resetTimer = setTimeout(() => {
          if (badge) badge.textContent = 'Copy';
        }, 2000);
      }
    });
  }
})();
