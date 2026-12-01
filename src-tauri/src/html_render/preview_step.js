async function runPreviewStep(step, source, destination) {
    if ((source && !source.isConnected) || (destination && !destination.isConnected)) throw new Error("Stale accessibility reference");
    let element = source ?? document.querySelector(step.selector);
    if (step.action === "wait_for") {
        const deadline = performance.now() + 3000;
        while (!element && performance.now() < deadline) {
            await new Promise(resolve => setTimeout(resolve, 40));
            element = document.querySelector(step.selector);
        }
    }
    if (!element) throw new Error("No element matched " + step.selector);
    switch (step.action) {
        case "focus":
            element.focus();
            return "focused";
        case "click":
            element.click();
            return "clicked";
        case "fill":
            if (!(element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement)) {
                throw new Error("Fill requires an input or textarea");
            }
            element.value = step.text;
            element.dispatchEvent(new Event("input", { bubbles: true }));
            element.dispatchEvent(new Event("change", { bubbles: true }));
            return "filled";
        case "hover":
            for (const type of ["pointerover", "mouseover", "mouseenter", "mousemove"]) {
                element.dispatchEvent(new MouseEvent(type, { bubbles: true, view: window }));
            }
            return "hovered";
        case "scroll":
            element.scrollBy(step.delta_x, step.delta_y);
            return "scrolled";
        case "select": {
            if (!(element instanceof HTMLSelectElement)) throw new Error("Select requires a native select");
            const selected = [...element.options].filter(option => step.values.includes(option.value) || step.values.includes(option.label));
            if (!selected.length || (!element.multiple && selected.length !== 1)) throw new Error("No unique matching option");
            for (const option of element.options) option.selected = selected.includes(option);
            element.dispatchEvent(new Event("input", { bubbles: true }));
            element.dispatchEvent(new Event("change", { bubbles: true }));
            return "selected";
        }
        case "drag": {
            const target = destination ?? document.querySelector(step.target);
            if (!target) throw new Error("No matching drop target");
            const transfer = new DataTransfer();
            for (const [node, type] of [[element, "dragstart"], [target, "dragover"], [target, "drop"], [element, "dragend"]]) {
                node.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: transfer }));
            }
            return "dragged";
        }
        case "upload": {
            if (!(element instanceof HTMLInputElement) || element.type !== "file") throw new Error("Upload requires a file input");
            const bytes = Uint8Array.from(atob(step.data_base64), ch => ch.charCodeAt(0));
            const transfer = new DataTransfer();
            transfer.items.add(new File([bytes], step.name));
            element.files = transfer.files;
            element.dispatchEvent(new Event("input", { bubbles: true }));
            element.dispatchEvent(new Event("change", { bubbles: true }));
            return "uploaded";
        }
        case "wait_for":
            return "found";
        case "read_text":
            return (element.innerText ?? element.textContent ?? "").slice(0, 4096);
    }
}
