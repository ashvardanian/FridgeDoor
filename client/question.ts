/**
 *  @file client/question.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief Answers a question: shows what looks like it at once, then only the photos that fit its
 *  place and dates.
 *
 *  A language model reads the question on the server, which takes a second or more, so photos
 *  matched by looks alone come first. What was understood becomes the conditions photos are
 *  matched by, and the address corrects them. They are shown as chips, and a tap on a place or a
 *  date corrects it. When nothing fits, it offers the photos that miss only one condition.
 */

import { type Asked, goTo, spellAddress } from "./navigation";
import { DAY, type Photo, ask, element, icon, make, now, openGrid, preview } from "./photos";

/** The most photos the server answers a search with, where there may be more. */
const PHOTOS_PER_SEARCH = 100;

/** What photos are matched by. A condition left out lets every photo through. */
interface Conditions {
    looks?: string;
    /** A town, region or country, and how far around it, in kilometers. */
    place?: { name: string; within?: number };
    dates?: Dates;
}

/** In seconds since 1970, from the first one until just before the last. */
type Dates = { from: number; to?: number } | { from?: undefined; to: number };

/** What the server understood of a question. */
interface Reading {
    conditions: Conditions;
    /** The place as the question spells it. */
    saidPlace?: string;
    /** The places it could mean, with how many photos each has, where that is known. */
    places: { name: string; count: number | null }[];
}

/** Questions read before, by the day they were asked, as “yesterday” moves. */
export type Readings = Map<string, Reading>;

/** Shows what looks like the question at once, and narrows it down when its places and dates are read. */
export async function openQuestion(asked: Asked, readings: Readings, signal: AbortSignal) {
    const show = openGrid(signal);
    const chips = element("chips");
    const closest = element("closest");
    // Stops the search by looks alone once a narrower one replaces it, or its page is left.
    const early = new AbortController();
    signal.addEventListener("abort", () => {
        early.abort();
        element<HTMLDialogElement>("sheet").close();
        chips.replaceChildren();
        closest.replaceChildren();
    });

    const { question } = asked;
    const asking = `${Math.floor(now() / DAY)} ${question}`;
    let reading = readings.get(asking);
    let plain: Promise<Photo[]> | undefined;
    if (!reading) {
        const progress = "Finding the place and dates";
        chips.replaceChildren(chip("looks", question), waiting("place", "Place"), waiting("date", "Date"));
        show([], progress);
        plain = find({ looks: question }, early.signal);
        // Its failure matters only when nothing narrower replaces it.
        plain.then((photos) => show(photos, progress), () => {});
        reading = await read(question, signal);
        if (reading) readings.set(asking, reading);
        // Without a reading, a question is matched by looks alone.
        else reading = { conditions: { looks: question }, places: [] };
    }

    const conditions = correct(reading.conditions, asked);
    chips.replaceChildren(...describe(reading, conditions, asked));
    const isPlain = routeOf(conditions) === routeOf({ looks: question });
    const photos = await (plain && isPlain ? plain : find(conditions, signal));
    early.abort();
    show(photos, photos.length ? countFound(photos.length) : "");
    if (!photos.length) closest.replaceChildren(...await suggest(reading.conditions, asked, signal));
}

async function read(question: string, signal: AbortSignal): Promise<Reading | undefined> {
    interface Answer {
        text: string;
        place: string | null;
        said_place: string | null;
        places: Reading["places"];
        within: number | null;
        from: number | null;
        to: number | null;
    }
    const route = `/api/question?${new URLSearchParams({ text: question, now: `${now()}` })}`;
    try {
        const { text, place, said_place, places, within, from, to } = await ask<Answer>(route, signal);
        const conditions: Conditions = {
            looks: text || undefined,
            place: place ? { name: place, within: within ?? undefined } : undefined,
            dates: from !== null ? { from, to: to ?? undefined } : to !== null ? { to } : undefined,
        };
        return { conditions, saidPlace: said_place ?? undefined, places };
    } catch (error) {
        if (signal.aborted) throw error;
        return undefined;
    }
}

/** Applies what the address corrects. Only the place that was read has a distance around it. */
function correct({ looks, place, dates }: Conditions, asked: Asked): Conditions {
    if (asked.place === "any") place = undefined;
    else if (place && asked.place && asked.place.name !== place.name) place = asked.place;
    if (asked.dates === "any") dates = undefined;
    return looks || place || dates ? { looks, place, dates } : { looks: asked.question };
}

function routeOf({ looks, place, dates }: Conditions) {
    const query = new URLSearchParams();
    if (looks) query.set("text", looks);
    if (place) query.set("place", place.name);
    if (place?.within) query.set("within", `${place.within}`);
    if (dates?.from !== undefined) query.set("from", `${dates.from}`);
    if (dates?.to !== undefined) query.set("to", `${dates.to}`);
    return `/api/search?${query}`;
}

const find = (conditions: Conditions, signal: AbortSignal) => ask<Photo[]>(routeOf(conditions), signal);

/** Lists what the photos are matched by, where a tap corrects the place or the dates. */
function* describe(reading: Reading, { looks, place, dates }: Conditions, asked: Asked) {
    if (looks) yield chip("looks", looks);
    const { conditions: read, saidPlace, places } = reading;
    if (read.place) yield correctable("place", place ? spellPlace(place) : "Anywhere", {
        title: "Place",
        origin: saidPlace,
        chosen: place?.name ?? "Anywhere",
        choices: [
            ...places.map((offered) => ({ ...offered, icon: "place", asked: { ...asked, place: offered } })),
            { name: "Anywhere", icon: "anywhere", asked: { ...asked, place: "any" } },
        ],
    });
    if (read.dates) yield correctable("date", dates ? spellDates(dates) : "Any date", {
        title: "Date",
        chosen: dates ? capitalize(spellDates(dates)) : "Any date",
        choices: [
            { name: capitalize(spellDates(read.dates)), icon: "date", asked: { ...asked, dates: undefined } },
            { name: "Any date", icon: "anywhere", asked: { ...asked, dates: "any" } },
        ],
    });
}

const label = (kind: string, text: string) => [icon(kind), make("span", {}, capitalize(text))];
const chip = (kind: string, text: string) => make("span", { className: `chip ${kind}` }, ...label(kind, text));
const waiting = (kind: string, text: string) =>
    make("span", { className: `chip ${kind} waiting` }, ...label(kind, text));

function correctable(kind: string, text: string, sheet: Sheet) {
    const onclick = async () => {
        const choice = await choose(sheet);
        if (choice && choice.name !== sheet.chosen) goTo(choice.asked);
    };
    return make("button", { className: `chip ${kind}`, onclick }, ...label(kind, text));
}

/** One way to correct a condition, and what is asked with it. */
interface Choice {
    name: string;
    icon: string;
    count?: number | null;
    asked: Asked;
}

interface Sheet {
    title: string;
    /** What the question said, where the choices are names for it. */
    origin?: string;
    /** The name of the choice that holds. */
    chosen: string;
    choices: Choice[];
}

/** Asks to pick one of the choices, answering none when the sheet is closed instead. */
function choose({ title, origin, chosen, choices }: Sheet) {
    const sheet = element<HTMLDialogElement>("sheet");
    const apply = element("apply");
    element("sheet-title").textContent = title;
    element("sheet-origin").textContent = origin ? `From “${origin}”` : "";
    return new Promise<Choice | undefined>((resolve) => {
        let picked: Choice | undefined;
        const pick = (choice: Choice) => {
            picked = choice;
            apply.textContent = choice.count == null ? "Show photos" : `Show ${countAll(choice.count)}`;
        };
        element("choices").replaceChildren(...choices.map((choice) => make("label", {},
            make("input", {
                type: "radio",
                name: "choice",
                checked: choice.name === chosen,
                onchange: () => pick(choice),
            }),
            icon(choice.icon),
            make("span", {}, choice.name),
            make("small", {}, choice.count == null ? "" : countAll(choice.count)))));
        choices.filter(({ name }) => name === chosen).forEach(pick);
        sheet.querySelector("form")!.onsubmit = () => resolve(picked);
        sheet.onclick = ({ target }) => {
            if (target === sheet) sheet.close();
        };
        sheet.onclose = () => resolve(undefined);
        sheet.showModal();
        sheet.querySelector<HTMLElement>("input:checked")?.focus();
    });
}

/** Offers the photos that miss only one condition, or all of them when each row would be empty. */
async function suggest(read: Conditions, asked: Asked, signal: AbortSignal) {
    const { looks, place, dates } = correct(read, asked);
    const what = capitalize(looks ?? "photos");
    const near = place ? ` ${place.within ? "near" : "in"} ${shorten(place.name)}` : "";
    const isBetween = dates?.from !== undefined && dates.to !== undefined;
    const when = dates ? `${isBetween ? " from" : ""} ${spellDates(dates)}` : "";

    const row = async (title: string, asked: Asked) => {
        const photos = await find(correct(read, asked), signal);
        if (!photos.length) return [];
        const count = make("small", {}, countFound(photos.length));
        const previews = photos.slice(0, 3).map(preview);
        return [make("a", { href: spellAddress(asked) }, make("strong", {}, title), count, icon("next"), ...previews)];
    };
    let rows = (await Promise.all([
        dates ? row(`${what}${near}, any date`, { ...asked, dates: "any" }) : [],
        place ? row(`${what}${when}, anywhere`, { ...asked, place: "any" }) : [],
    ])).flat();
    if (!rows.length && looks && place && dates) {
        rows = await row(`${what}, anywhere and any date`, { ...asked, place: "any", dates: "any" });
    }
    const lead = rows.length ? "These are close:" : "Try describing it in other words.";
    return [make("h2", {}, `No photos${near}${when}`), make("p", {}, lead), ...rows];
}

const countAll = (count: number) => (count === 1 ? "1 photo" : `${count} photos`);
const countFound = (count: number) => (count >= PHOTOS_PER_SEARCH ? `${count} closest photos` : countAll(count));

const spellPlace = ({ name, within }: { name: string; within?: number }) =>
    within ? `Within ${Math.round(within)} km of ${shorten(name)}` : shorten(name);
const shorten = (place: string) => place.split(",")[0];
const capitalize = (text: string) => text.charAt(0).toLocaleUpperCase() + text.slice(1);

/** Spells dates as whole years or months where they are, like “Dec 2025 – Feb 2026” or “since 2022”. */
function spellDates({ from, to }: Dates) {
    const bounds = [from, to].filter((bound) => bound !== undefined).map((bound) => new Date(bound * 1000));
    const isMonths = bounds.every((date) => date.getUTCDate() === 1);
    const isYears = isMonths && bounds.every((date) => date.getUTCMonth() === 0);
    const format = new Intl.DateTimeFormat(undefined, {
        year: "numeric",
        month: isYears ? undefined : "short",
        day: isMonths ? undefined : "numeric",
        timeZone: "UTC",
    });
    if (to === undefined) return `since ${format.format(from! * 1000)}`;
    const last = (to - 1) * 1000;
    return from === undefined ? `until ${format.format(last)}` : format.formatRange(from * 1000, last);
}
