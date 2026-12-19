/* Sanchay — Marigold Ledger interactions + WebGL "Pulse Constellation".
   External self-hosted script (CSP script-src 'self'): no inline handlers. */
(function () {
  'use strict';

  var reduceMotion = false;
  try {
    reduceMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  } catch (e) { reduceMotion = false; }

  /* ---------------------------------------------------------------
     1. Reveal-on-scroll
     --------------------------------------------------------------- */
  function initReveal() {
    var nodes = Array.prototype.slice.call(document.querySelectorAll('[data-reveal]'));
    if (!nodes.length) return;
    if (reduceMotion || !('IntersectionObserver' in window)) {
      nodes.forEach(function (n) { n.classList.add('is-visible'); });
      return;
    }
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          entry.target.classList.add('is-visible');
          io.unobserve(entry.target);
        }
      });
    }, { rootMargin: '0px 0px -6% 0px', threshold: 0.08 });
    nodes.forEach(function (n) { n.classList.add('reveal-ready'); io.observe(n); });
  }

  /* ---------------------------------------------------------------
     2. Client-side catalogue filter (Explore)
     --------------------------------------------------------------- */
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

  /* ---------------------------------------------------------------
     3. WebGL Pulse Constellation
     A living ledger field: drifting ledger nodes joined by fine
     rule-lines. Uses raw WebGL (no libraries) with a 2D canvas
     fallback and a pure-CSS static fallback underneath.
     --------------------------------------------------------------- */
  function initConstellations() {
    var canvases = document.querySelectorAll('canvas[data-webgl="constellation"]');
    Array.prototype.forEach.call(canvases, function (canvas) {
      var host = canvas.parentElement || canvas;
      var tone = canvas.getAttribute('data-tone') || 'light';
      var densityAttr = parseInt(canvas.getAttribute('data-density') || '44', 10);
      var nodeCount = isFinite(densityAttr) ? Math.max(14, Math.min(84, densityAttr)) : 44;

      var state = {
        canvas: canvas,
        host: host,
        tone: tone,
        nodes: [],
        pointer: { x: -10, y: -10, active: false },
        width: 0,
        height: 0,
        dpr: 1,
        raf: 0,
        visible: true,
        destroyed: false,
        t0: 0
      };

      function palette() {
        if (tone === 'pine') {
          return {
            points: [[0.91, 0.64, 0.18], [1.0, 0.93, 0.80], [0.73, 0.86, 0.78]],
            lines: [1.0, 0.95, 0.84]
          };
        }
        return {
          points: [[0.91, 0.56, 0.18], [0.07, 0.24, 0.17], [0.15, 0.42, 0.29]],
          lines: [0.45, 0.30, 0.16]
        };
      }

      function seedNodes() {
        var pal = palette();
        state.nodes = [];
        for (var i = 0; i < nodeCount; i++) {
          /* deterministic-ish distribution with gentle randomness */
          var x = (Math.sin(i * 12.9898 + 4.1414) * 43758.5453) % 1;
          var y = (Math.sin(i * 78.233 + 1.618) * 12543.123) % 1;
          x = Math.abs(x); y = Math.abs(y);
          x = 0.06 + x * 0.88;
          y = 0.06 + y * 0.88;
          var speed = 0.00026 + (i % 5) * 0.00005;
          var ang = (i * 2.399963) % (Math.PI * 2);
          var big = i % 7 === 0;
          var colorIdx = big ? 0 : (i % 3 === 1 ? 1 : (i % 3 === 2 ? 2 : 1));
          state.nodes.push({
            x: x, y: y,
            vx: Math.cos(ang) * speed,
            vy: Math.sin(ang) * speed,
            r: big ? 4.2 : (i % 4 === 0 ? 2.8 : 1.9),
            color: pal.points[colorIdx],
            phase: i * 0.73,
            anchorX: x,
            anchorY: y
          });
        }
      }

      function makeFallback(engine) {
        var ctx = canvas.getContext('2d');
        if (!ctx) return null;
        var pal = palette();
        function rgb(c, a) {
          return 'rgba(' + Math.round(c[0] * 255) + ',' + Math.round(c[1] * 255) + ',' + Math.round(c[2] * 255) + ',' + a + ')';
        }
        function step(timeMs) {
          if (state.destroyed) return;
          var t = (timeMs || 0) * 0.001;
          if (!reduceMotion) simulate(t, 0.0005);
          var w = state.width, h = state.height;
          ctx.setTransform(state.dpr, 0, 0, state.dpr, 0, 0);
          ctx.clearRect(0, 0, w, h);
          drawLines(ctx, w, h, pal, rgb);
          drawDots(ctx, w, h, pal, rgb, t);
        }
        return {
          engine: engine,
          resize: function () { /* sizing handled by shared resize */ },
          render: function (timeMs) {
            if (state.destroyed) return;
            step(timeMs);
            if (!reduceMotion && state.visible) state.raf = window.requestAnimationFrame(loop);
          },
          drawStatic: function () { step(0); }
        };
      }

      function drawLines(ctx, w, h, pal, rgb) {
        var maxDist = 0.235;
        for (var i = 0; i < state.nodes.length; i++) {
          var a = state.nodes[i];
          for (var j = i + 1; j < state.nodes.length; j++) {
            var b = state.nodes[j];
            var dx = a.x - b.x, dy = a.y - b.y;
            var d = Math.sqrt(dx * dx + dy * dy);
            if (d < maxDist) {
              var alpha = (1 - d / maxDist) * 0.28;
              ctx.strokeStyle = rgb(pal.lines, alpha);
              ctx.lineWidth = 0.65;
              ctx.beginPath();
              ctx.moveTo(a.x * w, a.y * h);
              ctx.lineTo(b.x * w, b.y * h);
              ctx.stroke();
            }
          }
        }
      }

      function drawDots(ctx, w, h, pal, rgb, t) {
        for (var i = 0; i < state.nodes.length; i++) {
          var n = state.nodes[i];
          var pulse = 1 + Math.sin(t * 0.9 + n.phase) * 0.18;
          var r = n.r * pulse;
          ctx.fillStyle = rgb(n.color, 0.16);
          ctx.beginPath();
          ctx.arc(n.x * w, n.y * h, r * 2.8, 0, Math.PI * 2);
          ctx.fill();
          ctx.fillStyle = rgb(n.color, 0.9);
          ctx.beginPath();
          ctx.arc(n.x * w, n.y * h, r, 0, Math.PI * 2);
          ctx.fill();
        }
      }

      function initGL() {
        var gl = null;
        try {
          var attrs = { alpha: true, antialias: true, premultipliedAlpha: false, preserveDrawingBuffer: false };
          gl = canvas.getContext('webgl', attrs) || canvas.getContext('experimental-webgl', attrs);
        } catch (e) { gl = null; }
        if (!gl) return null;

        var vsSrc = [
          'attribute vec2 a_pos;',
          'attribute float a_size;',
          'attribute vec4 a_color;',
          'varying vec4 v_color;',
          'void main() {',
          '  gl_Position = vec4(a_pos, 0.0, 1.0);',
          '  gl_PointSize = a_size;',
          '  v_color = a_color;',
          '}'
        ].join('\n');

        var fsSrc = [
          'precision mediump float;',
          'uniform float u_point;',
          'varying vec4 v_color;',
          'void main() {',
          '  if (u_point > 0.5) {',
          '    vec2 c = gl_PointCoord - vec2(0.5);',
          '    float d = length(c);',
          '    float core = 1.0 - smoothstep(0.12, 0.5, d);',
          '    float halo = (1.0 - smoothstep(0.32, 0.5, d)) * 0.45;',
          '    float a = clamp(core + halo, 0.0, 1.0);',
          '    gl_FragColor = vec4(v_color.rgb, v_color.a * a);',
          '  } else {',
          '    gl_FragColor = v_color;',
          '  }',
          '}'
        ].join('\n');

        function compile(type, src) {
          var shader = gl.createShader(type);
          gl.shaderSource(shader, src);
          gl.compileShader(shader);
          if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
            gl.deleteShader(shader);
            return null;
          }
          return shader;
        }
        var vs = compile(gl.VERTEX_SHADER, vsSrc);
        var fs = compile(gl.FRAGMENT_SHADER, fsSrc);
        if (!vs || !fs) return null;
        var program = gl.createProgram();
        gl.attachShader(program, vs);
        gl.attachShader(program, fs);
        gl.linkProgram(program);
        if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
        gl.useProgram(program);

        var aPos = gl.getAttribLocation(program, 'a_pos');
        var aSize = gl.getAttribLocation(program, 'a_size');
        var aColor = gl.getAttribLocation(program, 'a_color');
        var uPoint = gl.getUniformLocation(program, 'u_point');

        var lineBuf = gl.createBuffer();
        var pointBuf = gl.createBuffer();
        var pal = palette();
        var maxNodes = state.nodes.length;
        var lineData = new Float32Array(maxNodes * maxNodes * 14 * 4);
        var pointData = new Float32Array(maxNodes * 9);
        var lineCapacity = Math.floor(lineData.length / 7);
        var pointCapacity = maxNodes;

        gl.enable(gl.BLEND);
        gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
        gl.disable(gl.DEPTH_TEST);
        gl.clearColor(0, 0, 0, 0);

        function bindPointers(pos, size, color) {
          gl.enableVertexAttribArray(aPos);
          gl.enableVertexAttribArray(aSize);
          gl.enableVertexAttribArray(aColor);
          gl.vertexAttribPointer(aPos, 2, gl.FLOAT, false, 28, 0);
          gl.vertexAttribPointer(aSize, 1, gl.FLOAT, false, 28, 8);
          gl.vertexAttribPointer(aColor, 4, gl.FLOAT, false, 28, 12);
          if (pos || size || color) { /* keep signature for clarity */ }
        }

        function frame(timeMs) {
          if (state.destroyed) return;
          var t = (timeMs || 0) * 0.001;
          if (!reduceMotion && state.t0 === 0) state.t0 = timeMs || 1;
          if (!reduceMotion) simulate(t, 0.0005);

          gl.viewport(0, 0, canvas.width, canvas.height);
          gl.clear(gl.COLOR_BUFFER_BIT);

          /* --- rule lines --- */
          var maxDist = 0.235;
          var li = 0;
          for (var i = 0; i < state.nodes.length; i++) {
            var a = state.nodes[i];
            for (var j = i + 1; j < state.nodes.length; j++) {
              var b = state.nodes[j];
              var dx = a.x - b.x, dy = a.y - b.y;
              var d = Math.sqrt(dx * dx + dy * dy);
              if (d < maxDist && li + 14 <= lineData.length) {
                var alpha = (1 - d / maxDist) * 0.30;
                var ax = a.x * 2 - 1, ay = 1 - a.y * 2;
                var bx = b.x * 2 - 1, by = 1 - b.y * 2;
                lineData[li++] = ax; lineData[li++] = ay; lineData[li++] = 1;
                lineData[li++] = pal.lines[0]; lineData[li++] = pal.lines[1]; lineData[li++] = pal.lines[2]; lineData[li++] = alpha;
                lineData[li++] = bx; lineData[li++] = by; lineData[li++] = 1;
                lineData[li++] = pal.lines[0]; lineData[li++] = pal.lines[1]; lineData[li++] = pal.lines[2]; lineData[li++] = alpha;
              }
            }
          }
          if (li > 0) {
            gl.useProgram(program);
            gl.uniform1f(uPoint, 0.0);
            gl.bindBuffer(gl.ARRAY_BUFFER, lineBuf);
            gl.bufferData(gl.ARRAY_BUFFER, lineData.subarray(0, li), gl.DYNAMIC_DRAW);
            bindPointers();
            gl.drawArrays(gl.LINES, 0, li / 7);
          }

          /* --- nodes --- */
          var pi = 0;
          var scale = Math.min(state.width, state.height) / 360;
          var pointScale = Math.max(0.8, Math.min(2.1, scale / Math.max(1, state.dpr * 0.72)));
          for (var k = 0; k < state.nodes.length && k < pointCapacity; k++) {
            var n = state.nodes[k];
            var pulse = 1 + Math.sin(t * 0.9 + n.phase) * 0.18;
            var size = n.r * 2.6 * pulse * pointScale * state.dpr;
            pointData[pi++] = n.x * 2 - 1;
            pointData[pi++] = 1 - n.y * 2;
            pointData[pi++] = size;
            pointData[pi++] = n.color[0];
            pointData[pi++] = n.color[1];
            pointData[pi++] = n.color[2];
            pointData[pi++] = 0.92;
            /* halo point drawn larger underneath */
            pointData[pi++] = n.x * 2 - 1;
            pointData[pi++] = 1 - n.y * 2;
            pointData[pi++] = size * 3.1;
            pointData[pi++] = n.color[0];
            pointData[pi++] = n.color[1];
            pointData[pi++] = n.color[2];
            pointData[pi++] = 0.13;
            pi += 0; /* explicit no-op for alignment readability */
          }
          gl.useProgram(program);
          gl.uniform1f(uPoint, 1.0);
          gl.bindBuffer(gl.ARRAY_BUFFER, pointBuf);
          gl.bufferData(gl.ARRAY_BUFFER, pointData.subarray(0, pi), gl.DYNAMIC_DRAW);
          bindPointers();
          gl.drawArrays(gl.POINTS, 0, pi / 7);

          if (!reduceMotion && state.visible) state.raf = window.requestAnimationFrame(frame);
        }

        /* fix point buffer capacity: each node uses 2 vertices */
        pointData = new Float32Array(maxNodes * 2 * 7);

        return {
          engine: 'webgl',
          frame: frame,
          drawStatic: function () { frame(0); },
          resize: function () { /* viewport set each frame */ }
        };
      }

      function simulate(t, speed) {
        var p = state.pointer;
        var px = p.active ? p.x / Math.max(1, state.width) : -10;
        var py = p.active ? p.y / Math.max(1, state.height) : -10;
        for (var i = 0; i < state.nodes.length; i++) {
          var n = state.nodes[i];
          /* gentle drift back toward its ledger coordinate */
          var driftX = Math.sin(t * 0.35 + n.phase) * 0.012;
          var driftY = Math.cos(t * 0.28 + n.phase * 1.37) * 0.012;
          n.x += n.vx + (n.anchorX + driftX - n.x) * speed * 0.55;
          n.y += n.vy + (n.anchorY + driftY - n.y) * speed * 0.55;
          if (p.active) {
            var dx = n.x - px, dy = n.y - py;
            var d2 = dx * dx + dy * dy;
            if (d2 < 0.032) {
              var f = (0.032 - d2) * speed * 4.5;
              n.x += dx * f * 12;
              n.y += dy * f * 12;
            }
          }
          if (n.x < 0.03) { n.x = 0.03; n.vx = Math.abs(n.vx); }
          if (n.x > 0.97) { n.x = 0.97; n.vx = -Math.abs(n.vx); }
          if (n.y < 0.03) { n.y = 0.03; n.vy = Math.abs(n.vy); }
          if (n.y > 0.97) { n.y = 0.97; n.vy = -Math.abs(n.vy); }
        }
      }

      function resize() {
        var rect = host.getBoundingClientRect();
        var w = Math.max(1, Math.round(rect.width));
        var h = Math.max(1, Math.round(rect.height));
        state.width = w;
        state.height = h;
        var dpr = Math.min(window.devicePixelRatio || 1, 2);
        state.dpr = dpr;
        var pw = Math.round(w * dpr);
        var ph = Math.round(h * dpr);
        if (canvas.width !== pw || canvas.height !== ph) {
          canvas.width = pw;
          canvas.height = ph;
        }
        if (backend && backend.resize) backend.resize();
        if (backend && reduceMotion) backend.drawStatic();
      }

      var loop = function (timeMs) {
        if (state.destroyed) return;
        if (backend && backend.frame) {
          backend.frame(timeMs);
        } else if (backend && backend.render) {
          backend.render(timeMs);
        }
      };

      function recoverWithCanvas2d() {
        if (state.destroyed) return;
        if (state.raf) {
          window.cancelAnimationFrame(state.raf);
          state.raf = 0;
        }
        var replacement = canvas.cloneNode(false);
        replacement.removeAttribute('data-engine');
        canvas.replaceWith(replacement);
        canvas = replacement;
        state.canvas = replacement;
        backend = makeFallback('canvas2d');
        if (!backend) {
          replacement.classList.add('no-webgl');
          document.documentElement.removeAttribute('data-webgl');
          return;
        }
        replacement.setAttribute('data-engine', 'canvas2d');
        document.documentElement.setAttribute('data-webgl', 'canvas2d');
        resize();
        if (reduceMotion) {
          backend.drawStatic();
        } else {
          state.raf = window.requestAnimationFrame(loop);
        }
      }

      seedNodes();
      var backend = initGL();
      if (!backend) backend = makeFallback('canvas2d');
      if (!backend) {
        canvas.classList.add('no-webgl');
        return;
      }
      state.canvas.setAttribute('data-engine', backend.engine);
      document.documentElement.setAttribute('data-webgl', 'on');
      if (backend.engine === 'webgl') {
        canvas.addEventListener('webglcontextlost', function (ev) {
          ev.preventDefault();
          if (state.raf) {
            window.cancelAnimationFrame(state.raf);
            state.raf = 0;
          }
          recoverWithCanvas2d();
        });
      }

      resize();
      if (reduceMotion) {
        backend.drawStatic();
      } else {
        state.raf = window.requestAnimationFrame(loop);
      }

      var resizeRaf = 0;
      function queueResize() {
        if (resizeRaf) return;
        resizeRaf = window.requestAnimationFrame(function () {
          resizeRaf = 0;
          resize();
          if (reduceMotion) backend.drawStatic();
        });
      }
      if ('ResizeObserver' in window) {
        new ResizeObserver(queueResize).observe(host);
      } else {
        window.addEventListener('resize', queueResize);
      }

      host.addEventListener('pointermove', function (ev) {
        var rect = host.getBoundingClientRect();
        state.pointer.x = ev.clientX - rect.left;
        state.pointer.y = ev.clientY - rect.top;
        state.pointer.active = true;
      });
      host.addEventListener('pointerleave', function () {
        state.pointer.active = false;
      });

      if ('IntersectionObserver' in window && !reduceMotion) {
        var vis = new IntersectionObserver(function (entries) {
          entries.forEach(function (entry) {
            var nowVisible = entry.isIntersecting;
            var wasVisible = state.visible;
            state.visible = nowVisible;
            if (nowVisible && !wasVisible) {
              state.raf = window.requestAnimationFrame(loop);
            }
            if (!nowVisible && state.raf) {
              window.cancelAnimationFrame(state.raf);
              state.raf = 0;
            }
          });
        }, { threshold: 0.01 });
        vis.observe(host);
      }
    });
  }

  function boot() {
    initReveal();
    initFilters();
    initConstellations();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
