// Shared runtime for the NexQL site components generated from the design canvas.
// DCLogic: the small component base the canvas pages are written against, on top of Preact.
// The first client render matches the server render (theme "system", no browser state);
// after mount every component re-renders once with the real theme and browser state.
import { Component } from 'preact';
import { ROUTES } from './routes.js';

export class DCLogic extends Component {
  constructor(p) {
    super(p);
    this.state = {};
    const didMount = this.componentDidMount;
    this.componentDidMount = () => {
      this.__mounted = true;
      if (didMount) didMount.call(this);
      this.forceUpdate();
    };
  }
  render() {
    return this.constructor.__tpl(this.renderVals ? this.renderVals() : {}, this);
  }
}

// Canvas links ("Tour.dc.html#x") → real routes on this site or absolute URLs on a sibling site.
export function R(u) {
  if (typeof u !== 'string') return u;
  const m = u.match(/^([A-Za-z0-9]+)\.dc\.html(#.*)?$/);
  if (!m) return u;
  const base = ROUTES[m[1]];
  return base ? base + (m[2] || '') : u;
}

const KEY = 'nexql-theme';
function readTheme(self) {
  if (self._th) return self._th;
  let v = null;
  try { v = localStorage.getItem(KEY); } catch (e) { /* storage off */ }
  return v === 'light' || v === 'dark' || v === 'system' ? v : (self.props.theme || 'system');
}

export function brandOf(self) {
  const P = self.props, mounted = !!self.__mounted;
  const th = mounted ? readTheme(self) : 'system';
  let sys = false;
  if (mounted) { try { sys = window.matchMedia('(prefers-color-scheme: light)').matches; } catch (e) { /* no media queries */ } }
  const light = th === 'light' || (th === 'system' && sys);
  return {
    rootCls: (light ? 'light' : '') + (P.motion === false ? ' still' : ''),
    theme: th,
    setTheme: (v) => {
      self._th = v;
      try {
        if (window.__nexqlSetTheme) window.__nexqlSetTheme(v);
        else localStorage.setItem(KEY, v);
      } catch (e) { /* storage off: lasts for this page */ }
      self.forceUpdate();
    },
    lit: (e) => { const el = e.currentTarget, r = el.getBoundingClientRect(); el.style.setProperty('--mx', (e.clientX - r.left) + 'px'); el.style.setProperty('--my', (e.clientY - r.top) + 'px'); },
    mag: (e) => { const el = e.currentTarget, r = el.getBoundingClientRect(); el.style.setProperty('--tx', ((e.clientX - r.left - r.width / 2) * 0.22).toFixed(1) + 'px'); el.style.setProperty('--ty', ((e.clientY - r.top - r.height / 2) * 0.3).toFixed(1) + 'px'); },
    unmag: (e) => { e.currentTarget.style.setProperty('--tx', '0px'); e.currentTarget.style.setProperty('--ty', '0px'); }
  };
}
