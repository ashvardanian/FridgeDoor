/**
 *  @file client/library.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief All photos day by day, the newest first, loading older ones as the end comes near.
 *
 *  Days are counted on the clock of the camera, and "Today" on the clock of this screen, so a
 *  library left open overnight starts over.
 */

import { DAY, type Photo, ask, element, now, spell, tile } from "./photos";

const library = element<HTMLElement>("library");
const message = element<HTMLElement>("message");
const month = element<HTMLElement>("month");

const dayOf = (captured: number) => Math.floor(captured / DAY);
let loading = new AbortController();
let shownOn = 0;
let hiding = 0;

/** Lists all photos day by day, keeping what is already listed until the day changes. */
export async function showLibrary() {
    if (library.childElementCount && shownOn === dayOf(now())) return;
    loading.abort();
    loading = new AbortController();
    library.replaceChildren();
    shownOn = dayOf(now());
    await append("/api/timeline", loading.signal);
    if (!library.childElementCount) message.textContent = "No photos yet.";
}

async function append(route: string, signal: AbortSignal) {
    const photos = await ask<Photo[]>(route, signal);
    if (signal.aborted) return;
    for (const photo of photos) {
        const day = dayOf(photo.captured);
        let section = library.lastElementChild as HTMLElement | null;
        if (section?.dataset.day !== `${day}`) library.append((section = startDay(photo.captured)));
        section.lastElementChild!.append(tile(photo));
    }
    const oldest = photos[photos.length - 1];
    if (oldest) awaitOlder(oldest, signal);
}

/** Adds the next photos once the end of these comes near. */
function awaitOlder({ key, captured }: Photo, signal: AbortSignal) {
    const observer = new IntersectionObserver(async ([entry]) => {
        if (!entry.isIntersecting) return;
        observer.disconnect();
        try {
            await append(`/api/timeline?before=${captured}.${key}`, signal);
        } catch (error) {
            if (!signal.aborted) message.textContent = `Can't load older photos: ${(error as Error).message}.`;
        }
    }, { rootMargin: "100%" });
    observer.observe(library.lastElementChild!.lastElementChild!.lastElementChild!);
    signal.addEventListener("abort", () => observer.disconnect());
}

function startDay(captured: number) {
    const day = dayOf(captured);
    const section = document.createElement("section");
    section.dataset.day = `${day}`;
    section.dataset.month = spell(captured, { month: "short", year: "numeric" });
    const heading = document.createElement("h2");
    const recent = ["Today", "Yesterday"][shownOn - day];
    heading.textContent = recent ?? spell(captured, { day: "numeric", month: "long", year: "numeric" });
    const date = document.createElement("p");
    if (recent) date.textContent = spell(captured, { day: "numeric", month: "long" });
    const grid = document.createElement("div");
    grid.className = "grid";
    section.append(heading, date, grid);
    return section;
}

/** Names the month beside the scroll bar while the library moves. */
export function nameMonths() {
    addEventListener("scroll", () => {
        if (library.hidden) return;
        const middle = innerHeight / 2;
        const sections = Array.from(library.children) as HTMLElement[];
        month.textContent = sections.find((day) => day.getBoundingClientRect().bottom > middle)?.dataset.month ?? "";
        month.classList.toggle("shown", month.textContent !== "");
        clearTimeout(hiding);
        hiding = window.setTimeout(() => month.classList.remove("shown"), 900);
    }, { passive: true });
}
