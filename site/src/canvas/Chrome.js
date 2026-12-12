// Header or footer of the redesigned NexQL family, for pages that keep their own layout
// (docs, legal, per-theme pages). The wrapper uses display: contents, so the header stays
// sticky against the page and inherits the site skin's tokens.
import { h } from 'preact';
import { DCLogic, brandOf } from './runtime.js';
import Header from './Header.js';
import Footer from './Footer.js';

class Chrome extends DCLogic {
  brand() { return brandOf(this); }
  renderVals() { return this.brand(); }
}
Chrome.defaultProps = { site: 'vsc', part: 'header', active: '' };
Chrome.displayName = 'Chrome';
Chrome.__tpl = function (v, self) {
  const P = self.props;
  return h('div', { class: `th site-${P.site} ${v.rootCls}`, style: 'display: contents' },
    P.part === 'footer'
      ? h(Footer, { site: P.site, inPage: true })
      : h(Header, { site: P.site, active: P.active, theme: v.theme, onTheme: v.setTheme, inPage: true }));
};
export default Chrome;
