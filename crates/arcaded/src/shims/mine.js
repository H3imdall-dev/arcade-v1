/* Arcade V1.0: arcade.mine for app pages (2026-11-28): this arcade's mining and staking, for a Mine app. Reading needs
   nothing; starting or stopping asks the person on a card in the app window ("<app> wants to start mining ..."), each
   time, and the arcade then does what the Mine tab did.

     arcade.mine.status()           -> {mining: {...mine.status}, staking: {...stake.status}}
     arcade.mine.start({threads})   -> mine.start's answer (the person says yes first)
     arcade.mine.stop()             -> mine.stop's answer (the person says yes first)
     arcade.mine.stake(on)          -> stake.set's answer (the person says yes first)
     arcade.mine.check()            -> stake.check's answer (reads only) */
(function () {
  'use strict';
  window.arcade = window.arcade || {};
  if (window.arcade.mine) return;
  var seq = 0, waiting = {};
  function door(message) {
    if (window.parent === window) return Promise.reject(new Error('no viewer: open this page in the arcade'));
    return new Promise(function (resolve, reject) {
      message.arcade = 'mine';
      message.seq = ++seq;
      waiting[message.seq] = { resolve: resolve, reject: reject };
      window.parent.postMessage(message, '*');
    });
  }
  window.addEventListener('message', function (e) {
    if (e.source !== window.parent) return;
    var m = e.data || {};
    if (m.arcade !== 'mine' || !waiting[m.seq]) return;
    var w = waiting[m.seq];
    delete waiting[m.seq];
    if (m.ok) w.resolve(m.result); else w.reject(new Error(m.error || 'refused'));
  });
  window.arcade.mine = {
    status: function () { return door({ op: 'status' }); },
    start: function (o) { return door({ op: 'start', threads: o && o.threads }); },
    stop: function () { return door({ op: 'stop' }); },
    stake: function (on) { return door({ op: 'stake', on: on !== false }); },
    check: function () { return door({ op: 'check' }); }
  };
})();
