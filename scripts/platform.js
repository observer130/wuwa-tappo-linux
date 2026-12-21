(() => {
  const errorNames = new Set(['Error', 'TypeError', 'ReferenceError', 'SyntaxError', 'RangeError', 'EvalError', 'URIError', 'AggregateError']);

  function cleanMessage(value) {
    if (typeof value !== 'string') return 'Error details unavailable';
    if (/\b(?:wuwa-buddy|overseas-oauth|state|code|cuid|puid|user_?id|uid|token|access[_-]?token|refresh[_-]?token|id[_-]?token|infoToken|authorization|cookie|bearer|password|passwd|client[_-]?secret|sdk[_-]?openid)\b/i.test(value)) {
      return 'Sensitive error message omitted';
    }
    return value
      .replace(/(?:https?|wss?|tauri):\/\/[^\s<>"'()]+/gi, '[url omitted]')
      .replace(/[A-Za-z0-9_-]{32,}(?:\.[A-Za-z0-9_-]+)*/g, '[value omitted]')
      .replace(/[\x00-\x1f\x7f]/g, ' ')
      .slice(0, 400);
  }

  function sourceFrames(value) {
    if (typeof value !== 'string') return [];
    const locations = value.split('\n')
      .filter(line => /^\s*at\s|@|^(?:https?|wss?|tauri):\/\//.test(line))
      .map(line => line.replace(/[?#][^\s)]*/g, ''))
      .join('\n');
    return [...locations.matchAll(/(?:^|[\s/@(])([A-Za-z0-9_$.-]{1,120}\.m?js):(\d+)(?::(\d+))?/g)]
      .slice(0, 8)
      .map((match) => `${match[1]}:${match[2]}${match[3] ? `:${match[3]}` : ''}`);
  }

  function describeError(reason) {
    if (!(reason instanceof Error)) return null;
    return {
      name: errorNames.has(reason.name) ? reason.name : 'Error',
      message: cleanMessage(reason.message),
      frames: sourceFrames(reason.stack),
    };
  }

  function writeDiagnostic(message) {
    const invoke = window.__TAURI_INTERNALS__?.invoke ?? window.__TAURI__?.core?.invoke;
    if (typeof invoke !== 'function') {
      console.error('[Linux] Diagnostic bridge unavailable');
      return;
    }
    try {
      Promise.resolve(invoke('write_app_log', { level: 'error', message }))
        .catch(() => console.error('[Linux] Could not write diagnostic log'));
    } catch {
      console.error('[Linux] Could not write diagnostic log');
    }
  }

  window.addEventListener('error', event => {
    const error = describeError(event.error);
    const frames = error?.frames.length ? error.frames : sourceFrames(`at ${event.filename}:${event.lineno}:${event.colno}`);
    writeDiagnostic(`[webview] ${error ? `${error.name}: ${error.message}` : cleanMessage(event.message)}${frames.length ? ` at ${frames.join(' <- ')}` : ''}`);
  });
  window.addEventListener('unhandledrejection', event => {
    const error = describeError(event.reason);
    writeDiagnostic(error
      ? `[webview:unhandledrejection] ${error.name}: ${error.message}${error.frames.length ? ` at ${error.frames.join(' <- ')}` : ''}`
      : '[webview:unhandledrejection] Non-Error rejection');
  });

  function globalInputWarning(status) {
    const messages = {
      en: ['Input status unavailable', 'Join the input group and sign in again', 'Restart the app to resume input counting'],
      tw: ['無法讀取輸入狀態', '請加入 input 群組並重新登入', '請重新啟動應用程式以恢復輸入計數'],
      jp: ['入力状態を取得できません', 'input グループに参加して再ログインしてください', 'アプリを再起動して入力カウントを再開してください'],
      kr: ['입력 상태를 확인할 수 없습니다', 'input 그룹에 가입하고 다시 로그인하세요', '입력 집계를 재개하려면 앱을 다시 시작하세요'],
      fr: ['État des entrées indisponible', 'Rejoignez le groupe input et reconnectez-vous', 'Redémarrez l’application pour reprendre le comptage'],
      de: ['Eingabestatus nicht verfügbar', 'Der Gruppe input beitreten und erneut anmelden', 'Zum Fortsetzen der Zählung die App neu starten'],
      es: ['Estado de entrada no disponible', 'Únete al grupo input y vuelve a iniciar sesión', 'Reinicia la aplicación para reanudar el conteo'],
      pt: ['Estado de entrada indisponível', 'Entre no grupo input e faça login novamente', 'Reinicie o aplicativo para retomar a contagem'],
      th: ['ไม่พบสถานะอินพุต', 'เข้ากลุ่ม input แล้วเข้าสู่ระบบอีกครั้ง', 'เปิดแอปใหม่เพื่อนับอินพุตต่อ'],
    };
    let locale;
    try { locale = localStorage.getItem('wuwatappo-locale'); } catch {}
    const labels = Object.hasOwn(messages, locale) ? messages[locale] : messages.en;
    return labels[status?.error === 'input_status_unavailable' ? 0 : status?.granted ? 2 : 1];
  }

  const state = { nativeInput: false };
  const isMainWindow = window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label === 'main';
  if (isMainWindow) {
    // `contextmenu` stays available: the official dock opens the native context
    // menu from the DOM event, and suppressing it would make right-click dead.
    for (const type of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'dblclick']) {
      document.addEventListener(type, event => {
        if (state.nativeInput && event.isTrusted) {
          event.preventDefault();
          event.stopImmediatePropagation();
        }
      }, true);
    }
  }
  const initialize = async () => {
    const api = window.__TAURI__;
    if (!api) return;
    if (isMainWindow) {
      const reportMetrics = () => {
        api.core.invoke('report_webview_metrics', {
          devicePixelRatio: window.devicePixelRatio,
          innerWidth: window.innerWidth,
          innerHeight: window.innerHeight,
        }).catch(() => console.error('[Linux] Could not report webview metrics'));
      };
      reportMetrics();
      window.addEventListener('resize', reportMetrics, { passive: true });
    }
    let attemptedRecovery = false;
    let checking = false;
    let previousStatus;
    const update = status => {
      state.nativeInput = status?.running === true;
      if (!isMainWindow) return;
      if (status?.granted === false || status?.running) attemptedRecovery = false;
      let warning = document.getElementById('wuwatappo-input-status');
      if (status?.running) warning?.remove();
      else {
        if (!warning) {
          warning = document.createElement('div');
          warning.id = 'wuwatappo-input-status';
          warning.setAttribute('role', 'status');
          warning.style.cssText = 'position:fixed;z-index:2147483647;left:16px;bottom:16px;max-width:min(420px,calc(100vw - 64px));overflow-wrap:anywhere;padding:12px 16px;border-radius:10px;background:#fff2df;color:#59321a;font:14px/1.5 system-ui;box-shadow:0 2px 16px #0002;pointer-events:none';
          (document.body || document.documentElement).append(warning);
        }
        warning.textContent = typeof globalBuild !== 'undefined' && globalBuild
          ? globalInputWarning(status)
          : status?.error === 'input_status_unavailable'
          ? '无法读取键鼠监听状态。请把当前用户加入 input 组后重试。'
          : !status?.granted
            ? '键鼠计数已暂停：当前进程没有 input 组权限。请重新登录、执行 newgrp input，或使用 run.sh 启动。'
            : '已获得输入监听权限，但监听尚未启动。请在设置中重试，或重启应用。';
      }
      const signature = JSON.stringify([status?.granted ?? null, status?.running ?? null, status?.error ?? null]);
      if (signature !== previousStatus) {
        previousStatus = signature;
        api.core.invoke('write_app_log', { level: 'info', message: `[INPUT] granted=${status?.granted ?? 'unknown'} running=${!!status?.running} error=${status?.error ?? 'none'}` })
          .catch(() => console.error('[Linux] Could not write input status'));
      }
    };
    const check = async () => {
      if (checking) return;
      checking = true;
      try {
        const status = await api.core.invoke('get_input_status');
        update(status);
        if (isMainWindow && status.granted && !status.running && !attemptedRecovery) {
          attemptedRecovery = true;
          update(await api.core.invoke('resume_input_monitor'));
        }
      } catch {
        update({ granted: null, running: false, error: 'input_status_unavailable' });
      } finally { checking = false; }
    };
    try {
      await api.event.listen('wuwa-input-status', event => update(event.payload));
      await check();
      if (isMainWindow) {
        const timer = window.setInterval(check, 2000);
        window.addEventListener('pagehide', () => window.clearInterval(timer), { once: true });
      }
    } catch (error) {
      console.error('[Linux] Input status unavailable', String(error));
    }
  };
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', initialize, { once: true });
  else initialize();
})();
