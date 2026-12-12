// Generated from the NexQL design canvas (NextStep.dc.html) by dc2preact. Edit the canvas or this file, not both.
import { h, Fragment } from 'preact';
import { DCLogic, R, brandOf } from './runtime.js';


class Component extends DCLogic {
  renderVals() {
    const P = this.props;
    return {
      rootCls: P.inPage ? '' : 'th', href: P.href ?? 'Playground.dc.html', title: P.title ?? 'Now drive it yourself.', em: P.em ?? 'No install needed.',
      sub: P.sub ?? 'The playground runs the same workbench on sample data.', cta: P.cta ?? 'Open the playground', pad: P.pad ?? '40px 28px 140px',
      lit: (e) => { const el = e.currentTarget, r = el.getBoundingClientRect(); el.style.setProperty('--mx', (e.clientX - r.left) + 'px'); el.style.setProperty('--my', (e.clientY - r.top) + 'px'); }
    };
  }
}

Component.defaultProps = {"href":"Playground.dc.html","title":"Now drive it yourself.","em":"No install needed.","sub":"The playground runs the same workbench on sample data.","cta":"Open the playground","pad":"40px 28px 140px"};
Component.displayName = "NextStep";
Component.__tpl = function (v, self) { return h("section", {"class": v.rootCls, "style": `max-width: 1180px; margin: 0 auto; padding: ${v.pad ?? ""}; box-sizing: border-box; background: transparent`}, "\n", h("a", {"class": "lit card sr", "href": R(v.href), "onMouseMove": v.lit, "style": "display: flex; align-items: center; justify-content: space-between; gap: 28px; flex-wrap: wrap; padding: 40px 44px; color: var(--fg); text-decoration: none"}, "\n", h("span", {"style": "display: flex; flex-direction: column; gap: 12px; max-width: 640px"}, "\n", h("span", {"class": "lbl"}, "Next step"), "\n", h("span", {"style": "font-size: 34px; font-weight: 500; letter-spacing: -0.025em; line-height: 1.12"}, `${v.title ?? ""} `, h("span", {"class": "em"}, v.em)), "\n", h("span", {"style": "font-size: 16px; line-height: 1.6; color: var(--muted); font-weight: 300"}, v.sub), "\n"), "\n", h("span", {"class": "bp", "style": "display: inline-flex; align-items: center; gap: 10px; padding: 15px 24px; border-radius: 12px; font-weight: 600; font-size: 15px"}, `${v.cta ?? ""} `, h("span", {"class": "nsa"}, "→")), "\n"), "\n"); };
export default Component;
