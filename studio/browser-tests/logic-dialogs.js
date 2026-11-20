// Run against the disposable management QA server, never a user's database.
async function verifyLogicDialogs(page) {
  page.setDefaultTimeout(6000);
  await page.setViewportSize({ width: 1440, height: 1000 });
  const assert = (value, message) => {
    if (!value) throw Error(message);
  };
  const connection = page.getByRole("region", {
    name: "Connection, database and namespace",
  });
  assert(
    (await connection.innerText()).includes("127.0.0.1:18432"),
    "Requires the disposable QA server",
  );
  const nav = page.getByRole("navigation", { name: "Workspace" });
  const dialog = page.getByRole("dialog");
  if (await dialog.count())
    await dialog.getByRole("button", { name: "Close logic editor" }).click();
  await nav.getByRole("button", { name: "Logic", exact: true }).click();
  const suffix = Date.now();
  const triggerOrder = String(suffix % 1000000000);
  const editedOrder = String(Number(triggerOrder) + 1);
  const names = {
    function: `modal_function_${suffix}`,
    procedure: `modal_procedure_${suffix}`,
    trigger: `modal_trigger_${suffix}`,
  };
  const evidence = [];
  async function modal(title) {
    await page.getByRole("dialog", { name: title, exact: true }).waitFor();
    assert(
      (await dialog.getAttribute("aria-modal")) === "true",
      "Modal semantics",
    );
    assert(
      await page.locator("#root").evaluate((e) => e.inert),
      "Background must be inert",
    );
    assert(
      await dialog.evaluate((e) => e.contains(document.activeElement)),
      "Initial focus must stay inside modal",
    );
    const box = await dialog.boundingBox(),
      viewport = page.viewportSize();
    assert(
      box.x >= 0 &&
        box.y >= 0 &&
        box.x + box.width <= viewport.width &&
        box.y + box.height <= viewport.height,
      "Dialog must fit viewport",
    );
    const first = dialog.getByRole("button", { name: "Close logic editor" });
    const last = dialog.getByRole("button", {
      name: "Close editor",
      exact: true,
    });
    await first.focus();
    await page.keyboard.press("Shift+Tab");
    assert(
      await last.evaluate((e) => e === document.activeElement),
      "Shift+Tab wraps focus",
    );
    await page.keyboard.press("Tab");
    assert(
      await first.evaluate((e) => e === document.activeElement),
      "Tab wraps focus",
    );
    evidence.push(title);
  }
  for (const category of ["function", "procedure", "trigger"]) {
    // Each kind has its own tab; open it before using its table.
    await page
      .getByRole("tab", {
        name: new RegExp(`^${category[0].toUpperCase()}${category.slice(1)}s`),
      })
      .click();
    const search = page.getByRole("textbox", {
      name:
        category === "function"
          ? "Find a function or native routine"
          : `Find a ${category}`,
      exact: true,
    });
    await search.fill("no_match_qa");
    await page.waitForFunction(
      (e) =>
        e.parentElement.matches(":focus-within") &&
        / 2px$/.test(getComputedStyle(e.parentElement).boxShadow),
      await search.elementHandle(),
    );
    assert(
      await search.evaluate(
        (e) =>
          getComputedStyle(e).outlineStyle === "none" &&
          getComputedStyle(e).boxShadow === "none",
      ),
      "Focus must highlight the group, never the inner input",
    );
    assert(
      await search.evaluate(
        (e) =>
          !!e.parentElement.querySelector("svg") &&
          e.parentElement.classList.contains("input-group"),
      ),
      "Search icon must share input group",
    );
    await search.fill("");
    const opener = page.getByRole("button", {
      name: `Add ${category}`,
      exact: true,
    });
    await opener.click();
    await modal(`Add ${category}`);
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "detached" });
    assert(
      await opener.evaluate((e) => e === document.activeElement),
      "Escape restores opener focus",
    );
    assert(
      !(await page.locator("#root").evaluate((e) => e.inert)),
      "Closing restores background",
    );
    await opener.click();
    if (category === "function") {
      await dialog
        .getByRole("button", { name: "Save routine", exact: true })
        .click();
      await dialog.getByRole("alert").waitFor();
      assert(
        await dialog.isVisible(),
        "Invalid save must keep editor and error visible",
      );
      const choice = dialog.getByRole("combobox", {
        name: "Return type",
        exact: true,
      });
      await choice.click();
      await page
        .getByRole("listbox", { name: "Return type", exact: true })
        .waitFor();
      await page.keyboard.press("Escape");
      assert(await dialog.isVisible(), "Escape closes dropdown before editor");
    }
    if (category === "trigger") {
      await dialog
        .getByRole("textbox", { name: "Trigger name", exact: true })
        .fill(names.trigger);
      await dialog
        .getByRole("textbox", { name: "Execution order", exact: true })
        .fill(triggerOrder);
      const collection = dialog.getByRole("combobox", {
        name: "Trigger collection",
        exact: true,
      });
      await collection.click();
      await page.getByRole("option", { name: "cache_qa", exact: true }).click();
      await dialog
        .getByRole("combobox", { name: "Trigger routine", exact: true })
        .click();
      await page
        .getByRole("option", { name: "procedure_qa", exact: true })
        .click();
    } else {
      await dialog
        .getByRole("textbox", { name: "Routine name", exact: true })
        .fill(names[category]);
    }
    await dialog
      .getByRole("button", {
        name: category === "trigger" ? "Save trigger" : "Save routine",
        exact: true,
      })
      .click();
    await dialog.waitFor({ state: "detached" });
    const list = page.getByRole("table", {
      name:
        category === "function"
          ? "Functions"
          : category === "procedure"
            ? "Procedures"
            : "Triggers",
      exact: true,
    });
    const row = list.getByRole("row").filter({
      has: page.getByRole("rowheader", {
        name: names[category],
        exact: true,
      }),
    });
    await row.waitFor();
    await row.getByRole("button", { name: "Edit", exact: true }).click();
    await modal(
      category === "trigger"
        ? `Edit trigger ${names[category]}`
        : `Edit ${names[category]}`,
    );
    if (category === "trigger") {
      assert(
        await dialog
          .getByRole("textbox", { name: "Trigger name", exact: true })
          .isDisabled(),
        "Trigger name immutable during edit",
      );
      await dialog
        .getByRole("textbox", { name: "Execution order", exact: true })
        .fill(editedOrder);
    } else {
      const source = dialog.getByRole("textbox", {
        name: "Preserved editable SQL source",
        exact: true,
      });
      assert(
        (await source.inputValue()).includes(names[category]),
        "Edit must retain authored SQL source",
      );
    }
    await dialog
      .getByRole("button", {
        name: category === "trigger" ? "Save trigger" : "Save routine",
        exact: true,
      })
      .click();
    await dialog.waitFor({ state: "detached" });
    await row.waitFor();
    if (category === "trigger") {
      await row.getByText(new RegExp(`order ${editedOrder}\\b`)).waitFor();
      assert(
        (await row.innerText()).includes(`order ${editedOrder}`),
        "Trigger edit saved atomically",
      );
    }
  }
  await nav.getByRole("button", { name: "Data", exact: true }).click();
  await page
    .locator("aside")
    .getByRole("button", { name: "cache_qa Memory only", exact: true })
    .click();
  for (const tab of ["Logic", "Full-text"]) {
    await page
      .locator("main")
      .getByRole("button", { name: tab, exact: true })
      .click();
    assert(
      (await page.locator(".model-panels .mp-toolbar").count()) === 0,
      `${tab}: no duplicate toolbar`,
    );
    assert(
      (await page
        .locator(".model-panels")
        .getByRole("combobox", { name: "Collection", exact: true })
        .count()) === 0,
      `${tab}: no redundant collection selector`,
    );
    assert(
      (await page.locator(".model-panels .mp-storage").count()) === 0,
      `${tab}: no duplicate storage badge`,
    );
  }
  await page
    .locator("main")
    .getByRole("button", { name: "Logic", exact: true })
    .click();
  for (const category of ["function", "procedure", "trigger"]) {
    // Each kind has its own tab; open it before using its table.
    await page
      .getByRole("tab", {
        name: new RegExp(`^${category[0].toUpperCase()}${category.slice(1)}s`),
      })
      .click();
    await page
      .getByRole("button", { name: `Add ${category}`, exact: true })
      .click();
    await modal(`Add ${category}`);
    assert(
      (await dialog
        .getByRole("combobox", { name: "Trigger collection", exact: true })
        .count()) === 0,
      "Embedded editor keeps selected collection context",
    );
    await dialog
      .getByRole("button", { name: "Close editor", exact: true })
      .click();
  }
  await page.getByRole("tab", { name: /^Functions/ }).click();
  for (const size of [
    { width: 900, height: 700 },
    { width: 390, height: 844 },
  ]) {
    await page.setViewportSize(size);
    await page
      .getByRole("button", { name: "Add function", exact: true })
      .click();
    await modal("Add function");
    await dialog
      .getByRole("button", { name: "Add parameter", exact: true })
      .click();
    assert(
      await dialog.evaluate((e) => e.scrollWidth <= e.clientWidth),
      "Modal must not overflow horizontally",
    );
    assert(
      await dialog
        .locator(".mp-logic-dialog-body")
        .evaluate(
          (e) => e.clientHeight > 0 && e.scrollHeight >= e.clientHeight,
        ),
      "Body scrolls internally",
    );
    await dialog
      .getByRole("button", { name: "Close editor", exact: true })
      .click();
  }
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.getByRole("button", { name: "Add function", exact: true }).click();
  return { evidence, names };
}
