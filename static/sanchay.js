/* Sanchay — small progressive enhancements. The pages are fully rendered on
   the server, so nothing here is required for content or navigation.
   External self-hosted script (CSP script-src 'self'): no inline handlers. */
(function () {
  'use strict';

  /* Client-side catalogue filter on Explore. Matches on text the customer can
     see (brand name, product count, balance) and reports when nothing matches. */
  function initFilters() {
    var inputs = document.querySelectorAll('[data-filter-input]');
    Array.prototype.forEach.call(inputs, function (input) {
      var targetSel = input.getAttribute('data-filter-input');
      var list = targetSel ? document.querySelector(targetSel) : null;
      if (!list) return;
      var items = Array.prototype.slice.call(list.querySelectorAll('[data-filter-item]'));
      var empty = document.querySelector('[data-filter-empty]');
      input.addEventListener('input', function () {
        var q = input.value.trim().toLowerCase();
        var shown = 0;
        items.forEach(function (item) {
          var match = !q || item.textContent.toLowerCase().indexOf(q) !== -1;
          item.hidden = !match;
          item.classList.toggle('is-filtered-out', !match);
          if (match) shown++;
        });
        if (empty) empty.hidden = shown !== 0;
      });
    });
  }

  function boot() {
    initFilters();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
