import assert from "node:assert/strict";
import { describe, test } from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { getIconAccessibilityProps, icons, logos } from "../assets/icons";
import { HoloButton } from "./HoloButton";
import { IconButton } from "./IconButton";
import { resolveBackActionLabel } from "./ListConfig.back-action";

describe("IconButton", () => {
  test("renders a native button with required aria-label and focus-visible styling", () => {
    const html = renderToStaticMarkup(
      <IconButton label="Delete playlist">
        <icons.trashXmark />
      </IconButton>,
    );

    assert.match(html, /^<button /);
    assert.match(html, /type="button"/);
    assert.match(html, /aria-label="Delete playlist"/);
    assert.doesNotMatch(html, /aria-pressed=/);
    assert.match(html, /focus-visible:outline-2/);
    assert.match(html, /aria-hidden="true"/);
    assert.match(html, /focusable="false"/);
  });

  test("exposes aria-pressed when pressed prop is provided", () => {
    const pressedHtml = renderToStaticMarkup(
      <IconButton label="Remote share" pressed={true}>
        <icons.wifi />
      </IconButton>,
    );
    const unpressedHtml = renderToStaticMarkup(
      <IconButton label="Remote share" pressed={false}>
        <icons.wifiOff />
      </IconButton>,
    );

    assert.match(pressedHtml, /aria-label="Remote share"/);
    assert.match(pressedHtml, /aria-pressed="true"/);
    assert.match(unpressedHtml, /aria-label="Remote share"/);
    assert.match(unpressedHtml, /aria-pressed="false"/);
  });

  test("supports optional GlassSurface rendering with custom glassClassName", () => {
    const html = renderToStaticMarkup(
      <IconButton label="Back" glass glassClassName="inset-y-0 -left-2 right-0 z-0">
        <icons.arrowDown />
      </IconButton>,
    );

    assert.match(html, /data-glass-surface="button"/);
    assert.match(html, /inset-y-0 -left-2 right-0 z-0/);
    assert.match(html, /relative isolate/);
  });

  test("requires label prop at TypeScript compile time", () => {
    const createInvalidButton = () => (
      // @ts-expect-error label is required on IconButton
      <IconButton>
        <icons.check />
      </IconButton>
    );

    assert.equal(typeof createInvalidButton, "function");
  });
});

describe("HoloButton", () => {
  test("exposes aria-pressed when pressed prop is passed and includes focus-visible outline", () => {
    const html = renderToStaticMarkup(<HoloButton label="Sync" pressed={true} />);

    assert.match(html, /aria-label="Sync"/);
    assert.match(html, /aria-pressed="true"/);
    assert.match(html, /focus-visible:outline-2/);
  });
});

describe("decorative icon defaults", () => {
  test("defaults aria-hidden and focusable on shared SVG icons and logos", () => {
    const iconHtml = renderToStaticMarkup(<icons.trashXmark />);
    const logoHtml = renderToStaticMarkup(<logos.tauri />);

    assert.match(iconHtml, /aria-hidden="true"/);
    assert.match(iconHtml, /focusable="false"/);
    assert.match(logoHtml, /aria-hidden="true"/);
    assert.match(logoHtml, /focusable="false"/);
  });

  test("omits default aria-hidden when caller supplies aria-label or aria-labelledby", () => {
    assert.deepEqual(getIconAccessibilityProps({ "aria-label": "Wi-Fi connected" }), {
      "aria-hidden": undefined,
      focusable: undefined,
    });
    assert.deepEqual(getIconAccessibilityProps({ "aria-labelledby": "wifi-title" }), {
      "aria-hidden": undefined,
      focusable: undefined,
    });

    const labeledHtml = renderToStaticMarkup(<icons.wifi aria-label="Wi-Fi connected" />);
    assert.match(labeledHtml, /aria-label="Wi-Fi connected"/);
    assert.doesNotMatch(labeledHtml, /aria-hidden="true"/);
  });
});

describe("resolveBackActionLabel", () => {
  test("maps back action visual states to dynamic accessible names", () => {
    assert.equal(resolveBackActionLabel("back"), "Back");
    assert.equal(resolveBackActionLabel("check"), "Save changes");
    assert.equal(resolveBackActionLabel("processing"), "Saving changes");
  });
});
