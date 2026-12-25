/**
 *  @file client/library.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief All photos day by day, the newest first, loading older ones as the end comes near.
 *
 *  Days are counted on the clock of the camera, and "Today" on the clock of this screen, so a
 *  library left open overnight starts over. What is listed stays while other pages are open, and
 *  the element itself remembers the day it was listed on and which photos come next.
 */

import { DAY, type Photo, ask, element, make, now, spellTime, tile } from "./photos";

const library = element("library");
const message = element("message");
const month = element("month");

const dayOf = (captured: number) => Math.floor(captured / DAY);

/** Lists all photos day by day, keeping what is already listed until the day changes. */
export async function openLibrary(signal: AbortSignal) {
    nameMonths(signal);
    const today = `${dayOf(now())}`;
    if (library.dataset.today !== today) library.replaceChildren();
    library.dataset.today = today;
    if (library.childElementCount) return awaitOlder(signal);
    await append("/api/timeline", signal);
    if (!library.childElementCount) message.textContent = "No photos yet.";
}

async function append(route: string, signal: AbortSignal) {
    const photos = await ask<Photo[]>(route, signal);
    for (const photo of photos) {
        let section = library.lastElementChild as HTMLElement | null;
        if (section?.dataset.day !== `${dayOf(photo.captured)}`) library.append((section = startDay(photo.captured)));
        section.lastElementChild!.append(tile(photo));
    }
    const oldest = photos[photos.length - 1];
    library.dataset.older = oldest ? `/api/timeline?before=${oldest.captured}.${oldest.key}` : "";
    awaitOlder(signal);
}

/** Adds the next photos once the end of these comes near. */
function awaitOlder(signal: AbortSignal) {
    const { older } = library.dataset;
    if (!older) return;
    const observer = new IntersectionObserver(([entry]) => {
        if (!entry.isIntersecting) return;
        observer.disconnect();
        append(older, signal).catch((error: Error) => {
            if (!signal.aborted) message.textContent = `Can't load older photos: ${error.message}.`;
        });
    }, { rootMargin: "100%" });
    observer.observe(library.lastElementChild!.lastElementChild!.lastElementChild!);
    signal.addEventListener("abort", () => observer.disconnect());
}

function startDay(captured: number) {
    const recent = ["Today", "Yesterday"][Number(library.dataset.today) - dayOf(captured)];
    const section = make("section", {},
        make("h2", {}, recent ?? spellTime(captured, { day: "numeric", month: "long", year: "numeric" })),
        make("p", {}, recent ? spellTime(captured, { day: "numeric", month: "long" }) : ""),
        make("div", { className: "grid" }));
    section.dataset.day = `${dayOf(captured)}`;
    section.dataset.month = spellTime(captured, { month: "short", year: "numeric" });
    return section;
}

/** Names the month beside the scroll bar while the library moves. */
function nameMonths(signal: AbortSignal) {
    let hiding = 0;
    const hide = () => month.classList.remove("shown");
    const show = () => {
        const middle = innerHeight / 2;
        const sections = Array.from(library.children) as HTMLElement[];
        month.textContent = sections.find((day) => day.getBoundingClientRect().bottom > middle)?.dataset.month ?? "";
        month.classList.toggle("shown", month.textContent !== "");
        clearTimeout(hiding);
        hiding = window.setTimeout(hide, 900);
    };
    addEventListener("scroll", show, { passive: true });
    signal.addEventListener("abort", () => {
        removeEventListener("scroll", show);
        clearTimeout(hiding);
        hide();
    });
}
