/**
 *  @file client/photos.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief Photos as the server answers them: their times, their previews, the grid of those found,
 *  and the page of one photo with others like it.
 *
 *  Cameras write no time zone, so their times are counted and spelled as if they were UTC. The
 *  clock of this screen is shifted the same way before the two are compared.
 */

import { spellAddress } from "./navigation";

export interface Photo {
    key: string;
    /** When it was taken by the camera's own clock, in seconds since 1970. */
    captured: number;
}

interface Details {
    captured: number;
    city: string | null;
    region: string | null;
    country: string | null;
}

/** In seconds. */
export const DAY = 24 * 60 * 60;

export const element = <Kind extends HTMLElement>(id: string) => document.getElementById(id) as Kind;

export function make<Tag extends keyof HTMLElementTagNameMap>(
    tag: Tag,
    properties: Partial<HTMLElementTagNameMap[Tag]>,
    ...children: (Node | string)[]
) {
    const made = document.createElement(tag);
    Object.assign(made, properties);
    made.append(...children);
    return made;
}

/** Asks the server, and never answers a page that was left. */
export async function ask<Answer>(route: string, signal: AbortSignal): Promise<Answer> {
    const response = await fetch(route, { signal });
    if (!response.ok) throw new Error(`the server answered ${response.status}`);
    const answer = await response.json();
    // An answer read just before the signal still arrives, and TVs may lack `throwIfAborted`.
    if (signal.aborted) throw new DOMException("the page was left", "AbortError");
    return answer;
}

/** Spells a time by the camera's own clock, which knows no time zone. */
export function spellTime(captured: number, options: Intl.DateTimeFormatOptions) {
    return new Date(captured * 1000).toLocaleString(undefined, { ...options, timeZone: "UTC" });
}

/** The time on this screen's clock, counted like the times of photos. */
export function now() {
    const time = new Date();
    return Math.floor(time.getTime() / 1000) - time.getTimezoneOffset() * 60;
}

export function icon(name: string) {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
    use.setAttribute("href", `#icon-${name}`);
    svg.append(use);
    return svg;
}

export const preview = ({ key, captured }: Photo) => make("img", {
    loading: "lazy",
    src: `/media/${key}/grid`,
    alt: `Photo from ${spellTime(captured, { dateStyle: "long" })}`,
});

export const tile = (photo: Photo) =>
    make("a", { href: spellAddress({ page: "photo", key: photo.key }) }, preview(photo));

/** Opens the grid of photos found, returning what replaces them and their count. */
export function openGrid(signal: AbortSignal) {
    const grid = element("photos");
    const count = element("count");
    signal.addEventListener("abort", () => {
        grid.replaceChildren();
        count.textContent = "";
    });
    return (photos: Photo[], counted: string) => {
        const focused = grid.contains(document.activeElement) && document.activeElement!.getAttribute("href");
        grid.replaceChildren(...photos.map(tile));
        count.textContent = counted;
        if (!focused) return;
        const same = grid.querySelector<HTMLElement>(`[href="${focused}"]`);
        (same ?? grid.querySelector("a") ?? element("search")).focus({ preventScroll: true });
    };
}

/** Shows one photo, where and when it was taken, and others like it. */
export async function openPhoto(key: string, signal: AbortSignal) {
    const show = openGrid(signal);
    const place = element("place");
    const taken = element("taken");
    const viewer = element<HTMLDialogElement>("viewer");
    element<HTMLImageElement>("thumbnail").src = `/media/${key}/grid`;
    element("enlarge").onclick = () => {
        const alt = `${place.textContent} ${taken.textContent}`;
        Object.assign(element<HTMLImageElement>("photo"), { src: `/media/${key}/screen`, alt });
        viewer.showModal();
    };
    viewer.onclick = () => viewer.close();
    signal.addEventListener("abort", () => {
        viewer.close();
        place.textContent = taken.textContent = "";
    });

    const describe = async () => {
        const details = await ask<Details>(`/api/photos/${encodeURIComponent(key)}`, signal);
        const { captured, city, region, country } = details;
        const date = spellTime(captured, { day: "numeric", month: "short", year: "numeric" });
        const time = spellTime(captured, { hour: "numeric", minute: "2-digit" });
        const names = (city ?? region ?? country)?.split(", ");
        place.textContent = names ? [...new Set([names[0], names[names.length - 1]])].join(", ") : date;
        taken.textContent = names ? `${date}  ·  ${time}` : time;
    };
    const showSimilar = async () => {
        const similar = await ask<Photo[]>(`/api/similar/${encodeURIComponent(key)}`, signal);
        const others = similar.filter((photo) => photo.key !== key);
        show(others, others.length === 1 ? "1 match" : `${others.length} matches`);
    };
    await Promise.all([describe(), showSimilar()]);
}
