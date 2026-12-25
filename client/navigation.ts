/**
 *  @file client/navigation.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief Moves between pages by their address and back, and within a page with arrow keys.
 *
 *  The part of the address after `#` is the whole state, so links can be shared, and going back
 *  works as in any website. Leaving a page aborts its signal, and with it whatever it still loads.
 *
 *  A TV remote reaches everything with arrow keys. They pick the closest link, button or field in
 *  their direction. Left and right stay in their row, and up and down prefer whatever is straight
 *  ahead.
 */

export type Address = { page: "library" } | Asked | { page: "photo"; key: string };

/** A question, and how its reading was corrected. A part left out stays as it was read. */
export interface Asked {
    page: "question";
    question: string;
    place?: "any" | { name: string };
    dates?: "any";
}

function readAddress(hash: string): Address {
    const parts = new URLSearchParams(hash.slice(1));
    const question = parts.get("question");
    const key = parts.get("photo");
    const place = parts.get("place");
    if (question) return {
        page: "question",
        question,
        place: place === "any" ? place : place ? { name: place } : undefined,
        dates: parts.get("dates") === "any" ? "any" : undefined,
    };
    return key ? { page: "photo", key } : { page: "library" };
}

export function spellAddress(address: Address): string {
    switch (address.page) {
        case "library": return "";
        case "photo": return `#${new URLSearchParams({ photo: address.key })}`;
        case "question": {
            const { question, place, dates } = address;
            const parts = new URLSearchParams({ question });
            if (place) parts.set("place", place === "any" ? place : place.name);
            if (dates) parts.set("dates", dates);
            return `#${parts}`;
        }
    }
}

/** Moves to another address, or opens the same one afresh. */
export function goTo(address: Address) {
    const hash = spellAddress(address);
    if (hash === location.hash) dispatchEvent(new Event("hashchange"));
    else location.hash = hash;
}

/** Opens the page of every address, and returns to where each was left. Answers how to go back. */
export function followAddress(open: (address: Address, signal: AbortSignal) => Promise<void>) {
    /** The addresses visited here, so that going back never leaves the site. */
    const visited = [location.hash];
    /** The link followed from each page, to return to the same photo. */
    const left = new Map<string, { scroll: number; link: string }>();
    let visit = new AbortController();

    const follow = async () => {
        visit.abort();
        visit = new AbortController();
        const { signal } = visit;
        const address = readAddress(location.hash);
        if (address.page !== "library") scrollTo(0, 0);
        await open(address, signal);
        const place = left.get(location.hash);
        if (signal.aborted || !place) return;
        left.delete(location.hash);
        const links = Array.from(document.querySelectorAll<HTMLElement>(`main [href="${place.link}"]`));
        links.find((link) => link.offsetParent)?.focus({ preventScroll: true });
        scrollTo(0, place.scroll);
    };
    addEventListener("hashchange", () => {
        if (visited[visited.length - 2] === location.hash) visited.pop();
        else if (visited[visited.length - 1] !== location.hash) visited.push(location.hash);
        follow();
    });
    document.querySelector("main")!.addEventListener("click", ({ target }) => {
        const link = (target as Element).closest("a")?.getAttribute("href");
        if (link) left.set(location.hash, { scroll: scrollY, link });
    });
    history.scrollRestoration = "manual";
    follow();

    return () => {
        if (visited.length > 1) history.back();
        else if (location.hash) location.hash = "";
    };
}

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
