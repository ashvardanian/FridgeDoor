/**
 *  @file client/client.ts
 *  @author Ash Vardanian
 *  @date December 24, 2026
 *  @brief Opens the page that the address asks for, and wires up the controls all pages share.
 *
 *  The part of the address after `#` is the whole state: a question with its corrections, a photo
 *  to find others like, or neither for the library. So links can be shared, and going back works as
 *  in any website. Opening a page aborts whatever the last one still loads.
 */

import { nameMonths, showLibrary } from "./library";
import { type Photo, ask, element, spell, stopIfAborted, tile } from "./photos";
import { addressOf, answer } from "./question";
import { followRemote } from "./remote";

interface Details {
    captured: number;
    city: string | null;
    region: string | null;
    country: string | null;
}

const library = element<HTMLElement>("library");
const found = element<HTMLElement>("found");
const photos = element<HTMLElement>("photos");
const count = element<HTMLElement>("count");
const message = element<HTMLElement>("message");
const search = element<HTMLInputElement>("search");
const place = element<HTMLElement>("place");
const taken = element<HTMLElement>("taken");
const thumbnail = element<HTMLImageElement>("thumbnail");
const viewer = element<HTMLDialogElement>("viewer");
const photo = element<HTMLImageElement>("photo");

let latest = new AbortController();
/** The addresses visited here, so that going back never leaves the site. */
const visited = [location.hash];
/** Where each page was left, to return to the same photo. */
const left = new Map<string, { scroll: number; link: string }>();

async function open() {
    latest.abort();
    for (const dialog of document.querySelectorAll("dialog")) dialog.close();
    const { signal } = (latest = new AbortController());
    const address = new URLSearchParams(location.hash.slice(1));
    const question = address.get("question");
    const key = address.get("photo");
    const page = question ? "question" : key ? "photo" : "library";
    document.body.dataset.page = page;
    library.hidden = page !== "library";
    found.hidden = page === "library";
    search.value = question ?? "";
    element("title").textContent = question ? "Search" : "Image search";
    message.textContent = "";
    photos.replaceChildren();
    count.textContent = "";
    element("closest").replaceChildren();
    element("chips").replaceChildren();
    if (page !== "library") scrollTo(0, 0);
    try {
        if (question) {
            await answer({ question, place: address.get("place"), dates: address.get("dates") }, show, signal);
        } else if (key) {
            await showSimilar(key, signal);
        } else {
            await showLibrary();
        }
        if (!signal.aborted) restore();
    } catch (error) {
        if (!signal.aborted) message.textContent = `Can't load photos: ${(error as Error).message}.`;
    }
}

/** Replaces the photos found, keeping the focus among them. */
function show(page: Photo[]) {
    const focused = photos.contains(document.activeElement) && document.activeElement!.getAttribute("href");
    photos.replaceChildren(...page.map(tile));
    if (!focused) return;
    const same = photos.querySelector<HTMLElement>(`[href="${focused}"]`);
    (same ?? photos.querySelector("a") ?? search).focus({ preventScroll: true });
}

async function showSimilar(key: string, signal: AbortSignal) {
    thumbnail.src = `/media/${key}/grid`;
    place.textContent = taken.textContent = "";
    const describe = ask<Details>(`/api/photos/${encodeURIComponent(key)}`, signal).then((details) => {
        if (signal.aborted) return;
        const date = spell(details.captured, { day: "numeric", month: "short", year: "numeric" });
        const time = spell(details.captured, { hour: "numeric", minute: "2-digit" });
        const names = (details.city ?? details.region ?? details.country)?.split(", ");
        place.textContent = names ? [...new Set([names[0], names[names.length - 1]])].join(", ") : date;
        taken.textContent = names ? `${date}  ·  ${time}` : time;
    });
    const similar = await ask<Photo[]>(`/api/similar/${encodeURIComponent(key)}`, signal);
    stopIfAborted(signal);
    const others = similar.filter((photo) => photo.key !== key);
    show(others);
    count.textContent = others.length === 1 ? "1 match" : `${others.length} matches`;
    await describe;
}

/** Returns to the photo that was opened from this page. */
function restore() {
    const place = left.get(location.hash);
    if (!place) return;
    left.delete(location.hash);
    const root = library.hidden ? found : library;
    root.querySelector<HTMLElement>(`[href="${place.link}"]`)?.focus({ preventScroll: true });
    scrollTo(0, place.scroll);
}

function goBack() {
    if (visited.length > 1) history.back();
    else if (location.hash) location.hash = "";
}

addEventListener("hashchange", () => {
    if (visited[visited.length - 2] === location.hash) visited.pop();
    else visited.push(location.hash);
    open();
});
element("found").addEventListener("click", remember);
library.addEventListener("click", remember);
function remember(event: Event) {
    const link = (event.target as Element).closest("a")?.getAttribute("href");
    if (link) left.set(location.hash, { scroll: scrollY, link });
}

element("question").onsubmit = (event) => {
    event.preventDefault();
    const question = search.value.trim();
    const address = question && addressOf({ question, place: null, dates: null });
    if (address && address === location.hash) open();
    else location.hash = address;
    search.blur();
};
element("back").onclick = goBack;
element("close").onclick = goBack;
element("words").onclick = () => setTimeout(() => search.focus());
element("enlarge").onclick = () => {
    photo.src = thumbnail.src.replace(/grid$/, "screen");
    photo.alt = `${place.textContent} ${taken.textContent}`;
    viewer.showModal();
};
for (const dialog of document.querySelectorAll("dialog")) {
    dialog.addEventListener("click", ({ target }) => {
        if (target === dialog || target === photo) dialog.close();
    });
}

history.scrollRestoration = "manual";
followRemote(goBack);
nameMonths();
open();
