/**
 *  @file client/remote.ts
 *  @author Ash Vardanian
 *  @date December 24, 2026
 *  @brief Moves the focus with arrow keys, so a TV remote reaches everything.
 *
 *  It picks the closest link, button or field in the direction of the key. Left and right stay in
 *  their row, and up and down prefer whatever is straight ahead.
 */

/** Moves the focus to whatever lies in the direction of an arrow key, as a TV remote needs. */
export function followRemote(goBack: () => void) {
    addEventListener("keydown", (event) => {
        // A dialog's own controls already follow the arrows, Enter and Escape.
        if (document.querySelector("dialog[open]") || event.defaultPrevented) return;
        const current = document.activeElement as HTMLElement;
        const input = current instanceof HTMLInputElement ? current : undefined;
        if (event.key === "Escape" && !input?.value) return goBack();

        const direction = { ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] }[event.key];
        if (!direction || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
        const [x, y] = direction;
        if (input && x && input.selectionStart !== (x < 0 ? 0 : input.value.length)) return;
        const next = current === document.body ? firstPhoto() : closest(current, x, y);
        if (!next) return;
        next.focus();
        event.preventDefault();
    });
}

function firstPhoto() {
    const photos = Array.from(document.querySelectorAll<HTMLElement>(".grid a"));
    return photos.find((photo) => photo.offsetParent && photo.getBoundingClientRect().top >= 0)
        ?? document.getElementById("search");
}

function closest(current: HTMLElement, x: number, y: number) {
    const from = current.getBoundingClientRect();
    let best: HTMLElement | undefined;
    let shortest = Infinity;
    for (const target of document.querySelectorAll<HTMLElement>("a, button, input")) {
        if (target === current || !target.offsetParent) continue;
        const to = target.getBoundingClientRect();
        const ahead = x ? (x > 0 ? to.left - from.right : from.left - to.right)
            : (y > 0 ? to.top - from.bottom : from.top - to.bottom);
        const aside = x ? gap(from.top, from.bottom, to.top, to.bottom) : gap(from.left, from.right, to.left, to.right);
        // Left and right stay in their row.
        if (ahead < -1 || (x && aside > 0)) continue;
        const drift = Math.abs(x ? from.top + from.bottom - to.top - to.bottom : from.left - to.left);
        const distance = 1000 * ahead + 100 * aside + drift;
        if (distance < shortest) [best, shortest] = [target, distance];
    }
    return best;
}

/** How far apart two spans are, or zero when they overlap. */
function gap(start: number, end: number, otherStart: number, otherEnd: number) {
    return Math.max(0, otherStart - end + 1, start - otherEnd + 1);
}
