/**
 *  @file client/photos.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief What every page needs: asking the server, spelling dates and showing previews.
 *
 *  Cameras write no time zone, so their times are counted and spelled as if they were UTC. The
 *  clock of this screen is shifted the same way before the two are compared.
 */

export interface Photo {
    key: string;
    /** When it was taken by the camera's own clock, in seconds since 1970. */
    captured: number;
}

/** In seconds. */
export const DAY = 24 * 60 * 60;

export const element = <Kind extends HTMLElement>(id: string) => document.getElementById(id) as Kind;

export async function ask<Answer>(route: string, signal?: AbortSignal): Promise<Answer> {
    const response = await fetch(route, { signal });
    if (!response.ok) throw new Error(`the server answered ${response.status}`);
    return response.json();
}

/** Ends work whose page was left, as `signal.throwIfAborted` is missing on older TVs. */
export function stopIfAborted(signal: AbortSignal) {
    if (signal.aborted) throw new DOMException("the page was left", "AbortError");
}

/** Spells a time by the camera's own clock, which knows no time zone. */
export function spell(captured: number, options: Intl.DateTimeFormatOptions) {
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

export function preview({ key, captured }: Photo) {
    const image = document.createElement("img");
    image.src = `/media/${key}/grid`;
    image.alt = `Photo from ${spell(captured, { dateStyle: "long" })}`;
    image.loading = "lazy";
    return image;
}

export function tile(photo: Photo) {
    const link = document.createElement("a");
    link.href = `#photo=${photo.key}`;
    link.append(preview(photo));
    return link;
}

export function countPhotos(count: number) {
    // The server answers no more than the closest hundred.
    if (count >= 100) return `${count} closest photos`;
    return count === 1 ? "1 photo" : `${count} photos`;
}
