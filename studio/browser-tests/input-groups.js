// Run against an authenticated Studio tab with a readable collection.
// Uses only focus, hover, filters and profile inspection; it never saves database changes.
async function verifyInputGroups(page) {
  page.setDefaultTimeout(6000);
  const assert = (condition, message) => {
    if (!condition) throw Error(message);
  };
  const measurements = [];
  const measure = (input) =>
    input.evaluate((element) => {
      const group = element.parentElement;
      const inputStyle = getComputedStyle(element);
      const groupStyle = getComputedStyle(group);
      const box = group.getBoundingClientRect();
      const field = element.getBoundingClientRect();
      const icon = group.querySelector("svg").getBoundingClientRect();
      return {
        outline: inputStyle.outlineStyle,
        inputShadow: inputStyle.boxShadow,
        shadow: groupStyle.boxShadow,
        border: groupStyle.borderColor,
        display: groupStyle.display,
        font: inputStyle.fontSize,
        height: box.height,
        aligned:
          Math.abs(icon.top + icon.height / 2 - field.top - field.height / 2) <=
          1,
        contained: field.left >= box.left && field.right <= box.right,
        groupFocused: group.matches(":focus-within"),
      };
    });
  async function settled(input) {
    await page.waitForFunction(
      (el) =>
        el.parentElement.matches(":focus-within") &&
        / 2px$/.test(getComputedStyle(el.parentElement).boxShadow),
      await input.elementHandle(),
    );
    return measure(input);
  }
  async function check(input, label) {
    await page.locator(".brand").focus();
    const idle = await measure(input);
    await input.hover();
    await page.waitForFunction(
      (el) =>
        getComputedStyle(el.parentElement).borderColor === "rgb(174, 191, 183)",
      await input.elementHandle(),
    );
    assert(
      (await measure(input)).outline === "none",
      `${label}: hover must not frame the inner input`,
    );
    await input.focus();
    const focused = await settled(input);
    assert(
      focused.display === "flex",
      `${label}: icon and input must share a flex row`,
    );
    assert(
      focused.outline === "none" && focused.inputShadow === "none",
      `${label}: inner input must not draw a focus ring`,
    );
    assert(focused.shadow !== "none", `${label}: outer group must show focus`);
    assert(
      focused.aligned && focused.contained,
      `${label}: icon/input alignment or containment failed`,
    );
    assert(
      focused.font === idle.font && focused.height === idle.height,
      `${label}: focus must not resize the field`,
    );
    measurements.push({ label, ...focused });
  }
  await page.getByText("Connected over mTLS", { exact: true }).waitFor();
  await check(page.locator(".sidebar-search input"), "Sidebar search");
  // The switcher starts collapsed to a summary; expand it before using its selects.
  await page.locator(".ws-summary[aria-expanded=false]").click();
  for (const name of ["Connection", "Database", "Namespace"]) {
    await page.getByRole("combobox", { name, exact: true }).click();
    const search = page.getByRole("combobox", {
      name: `Search ${name}`,
      exact: true,
    });
    await search.waitFor();
    // Keep the popup open while checking its own focused search row.
    const focused = await settled(search);
    assert(
      focused.outline === "none" &&
        focused.shadow !== "none" &&
        focused.aligned &&
        focused.contained,
      `${name}: dropdown search must highlight the entire aligned group`,
    );
    measurements.push({ label: `${name} dropdown`, ...focused });
    await search.press("Escape");
  }
  await page
    .getByRole("navigation", { name: "Workspace", exact: true })
    .getByRole("button", { name: "Data", exact: true })
    .click();
  const search = page.getByRole("textbox", {
    name: "Search current page",
    exact: true,
  });
  await search.waitFor();
  await check(search, "Data search");
  const height = (await measure(search)).height;
  await search.fill("focus-regression");
  const clear = page.getByRole("button", { name: "Clear search", exact: true });
  await clear.focus();
  assert(
    (await settled(search)).groupFocused,
    "Clear button focus must keep the outer group active",
  );
  assert(
    (await measure(search)).height === height,
    "Suffix button must not change group height",
  );
  await clear.press("Enter");
  assert((await search.inputValue()) === "", "Keyboard clear must still work");
  await page
    .getByRole("button", { name: "Manage connections", exact: true })
    .click();
  const dialog = page.getByRole("dialog", {
    name: "Connection profiles",
    exact: true,
  });
  const plain = dialog.getByRole("textbox", {
    name: "Connection name",
    exact: true,
  });
  await plain.click();
  assert(
    await plain.evaluate((el) => getComputedStyle(el).outlineStyle !== "none"),
    "Standalone fields must retain their focus indicator",
  );
  for (const name of ["Default database", "Default namespace"]) {
    await dialog.getByRole("combobox", { name, exact: true }).click();
    const input = page.getByRole("combobox", {
      name: `Search ${name}`,
      exact: true,
    });
    await input.waitFor();
    const focused = await settled(input);
    assert(
      focused.outline === "none" &&
        focused.shadow !== "none" &&
        focused.aligned &&
        focused.contained,
      `${name}: profile dropdown must use the same group focus behavior`,
    );
    measurements.push({ label: name, ...focused });
    await input.press("Escape");
  }
  await dialog
    .getByRole("button", { name: "Close workspace dialog", exact: true })
    .click();
  for (const width of [1440, 900, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await check(search, `Data search at ${width}px`);
    assert(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
      `Document overflows at ${width}px`,
    );
  }
  await page.setViewportSize({ width: 1440, height: 900 });
  return measurements;
}
