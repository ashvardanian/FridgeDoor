/**
 *  @file client/question.ts
 *  @author Ash Vardanian
 *  @date December 25, 2026
 *  @brief Answers a question: shows what looks like it at once, then only the photos that fit its
 *  place and dates.
 *
 *  A language model reads the question on the server, which takes a second or more, so photos
 *  matched by looks alone come first. What was understood is shown as chips, and a tap on a place
 *  or a date corrects it. When nothing fits, it offers the photos that miss only one of the
 *  conditions.
 */

import { DAY, type Photo, ask, countPhotos, element, icon, now, preview, stopIfAborted } from "./photos";

/** What the server understood of a question. */
interface Reading {
    /** What is left to match by looks. */
    text: string;
    place: string | null;
    said_place: string | null;
    places: { name: string; count: number | null }[];
    /** How far around the place, in kilometers. */
    within: number | null;
    from: number | null;
    to: number | null;
}

/** What the address asks for: a question, and what was corrected in its reading. */
interface Asked {
    question: string;
    place: string | null;
    dates: string | null;
}

interface Choice {
    name: string;
    value: string | null;
    icon: string;
    count?: number | null;
}

const ANY = "any";
const chips = element<HTMLElement>("chips");
const count = element<HTMLElement>("count");
const closest = element<HTMLElement>("closest");
const sheet = element<HTMLDialogElement>("sheet");
const choices = element<HTMLElement>("choices");
const apply = element<HTMLButtonElement>("apply");

/** Reading takes a model, so a question is read once a day, as “yesterday” moves. */
const readings = new Map<string, Reading>();
const keyOf = (question: string) => `${Math.floor(now() / DAY)} ${question}`;

export function addressOf({ question, place, dates }: Asked) {
    const address = new URLSearchParams({ question });
    if (place) address.set("place", place);
    if (dates) address.set("dates", dates);
    return `#${address}`;
}

/** Shows what looks like the question at once, and narrows it down when its places and dates are read. */
export async function answer(asked: Asked, show: (photos: Photo[]) => void, signal: AbortSignal) {
    closest.replaceChildren();
    const known = readings.get(keyOf(asked.question));
    // Stops the search by looks alone once a narrower one replaces it, or its page is left.
    const early = new AbortController();
    signal.addEventListener("abort", () => early.abort());
    const plain = known ? undefined : find({ text: asked.question }, early.signal);
    // Its failure matters only when nothing narrower replaces it.
    plain?.then(show, () => {});
    if (!known) {
        chips.replaceChildren(chip("looks", asked.question), waiting("place", "Place"), waiting("date", "Date"));
        count.textContent = "Finding the place and dates";
    }

    const reading = known ?? await read(asked.question, signal);
    stopIfAborted(signal);
    if (!reading || !(reading.place || hasDates(reading))) {
        const text = reading?.text || asked.question;
        chips.replaceChildren(chip("looks", text));
        const photos = await (plain && text === asked.question ? plain : find({ text }, signal));
        stopIfAborted(signal);
        early.abort();
        show(photos);
        count.textContent = countPhotos(photos.length);
        return;
    }

    const wanted = correct(reading, asked);
    describe(reading, wanted, asked);
    const photos = await find(wanted, signal);
    stopIfAborted(signal);
    early.abort();
    show(photos);
    count.textContent = photos.length ? countPhotos(photos.length) : "";
    if (!photos.length) await suggest(wanted, asked, signal);
}

async function read(question: string, signal: AbortSignal) {
    try {
        const route = `/api/question?${new URLSearchParams({ text: question, now: `${now()}` })}`;
        const reading = await ask<Reading>(route, signal);
        readings.set(keyOf(question), reading);
        return reading;
    } catch {
        return undefined;
    }
}

type Wanted = Partial<Pick<Reading, "text" | "place" | "within" | "from" | "to">>;

const hasDates = ({ from, to }: Wanted) => from != null || to != null;

/** Applies what the address corrects. */
function correct(reading: Reading, { question, place, dates }: Asked): Wanted {
    const wanted: Wanted = { ...reading, place: place === ANY ? null : place ?? reading.place };
    // Only the place that was read has a distance around it.
    if (wanted.place !== reading.place) wanted.within = null;
    if (dates === ANY) Object.assign(wanted, { from: null, to: null });
    if (!wanted.text && !wanted.place && !hasDates(wanted)) wanted.text = question;
    return wanted;
}

function find({ text, place, within, from, to }: Wanted, signal: AbortSignal) {
    const query = new URLSearchParams();
    if (text) query.set("text", text);
    if (place) query.set("place", place);
    if (place && within) query.set("within", `${within}`);
    if (from != null) query.set("from", `${from}`);
    if (to != null) query.set("to", `${to}`);
    return ask<Photo[]>(`/api/search?${query}`, signal);
}

/** Lists what the photos are matched by, where a tap corrects the place or the dates. */
function describe(reading: Reading, wanted: Wanted, asked: Asked) {
    const found: HTMLElement[] = [];
    if (wanted.text) found.push(chip("looks", wanted.text));
    if (reading.place) {
        const places = reading.places.map(({ name, count }) => ({ name, value: name, icon: "place", count }));
        const chosen = wanted.place ?? ANY;
        const button = chip("place", wanted.place ? spellPlace(wanted) : "Anywhere", "button");
        button.onclick = () => choose("Place", reading.said_place, chosen, [
            ...places,
            { name: "Anywhere", value: ANY, icon: "anywhere" },
        ], (place) => (location.hash = addressOf({ ...asked, place })));
        found.push(button);
    }
    if (hasDates(reading)) {
        const isDated = hasDates(wanted);
        const button = chip("date", isDated ? spellDates(wanted) : "Any date", "button");
        button.onclick = () => choose("Date", null, isDated ? null : ANY, [
            { name: capitalize(spellDates(reading)), value: null, icon: "date" },
            { name: "Any date", value: ANY, icon: "anywhere" },
        ], (dates) => (location.hash = addressOf({ ...asked, dates })));
        found.push(button);
    }
    chips.replaceChildren(...found);
}

function chip(kind: string, text: string, tag: "span" | "button" = "span") {
    const chip = document.createElement(tag);
    chip.className = `chip ${kind}`;
    const label = document.createElement("span");
    label.textContent = capitalize(text);
    chip.append(icon(kind), label);
    return chip;
}

function waiting(kind: string, text: string) {
    const pending = chip(kind, text);
    pending.classList.add("waiting");
    return pending;
}

function choose(
    title: string,
    origin: string | null,
    chosen: string | null,
    options: Choice[],
    correct: (value: string | null) => void,
) {
    element("sheet-title").textContent = title;
    element("sheet-origin").textContent = origin ? `From “${origin}”` : "";
    const inputs = options.map((option) => {
        const label = document.createElement("label");
        const input = document.createElement("input");
        input.type = "radio";
        input.name = "choice";
        input.checked = option.value === chosen;
        input.onchange = () => (apply.textContent = invite(option));
        const name = document.createElement("span");
        name.textContent = option.name;
        const photos = document.createElement("small");
        if (option.count != null) photos.textContent = countPlace(option.count);
        label.append(input, icon(option.icon), name, photos);
        if (input.checked) apply.textContent = invite(option);
        return { label, input, option };
    });
    choices.replaceChildren(...inputs.map(({ label }) => label));
    sheet.querySelector("form")!.onsubmit = () => {
        const picked = inputs.find(({ input }) => input.checked)?.option;
        if (picked && picked.value !== chosen) correct(picked.value);
    };
    sheet.showModal();
    inputs.find(({ input }) => input.checked)?.input.focus();
}

const countPlace = (count: number) => (count === 1 ? "1 photo" : `${count} photos`);
const invite = ({ count }: Choice) => (count == null ? "Show photos" : `Show ${countPlace(count)}`);

/** Offers the photos that miss only one of the conditions, or all of them when each row would be empty. */
async function suggest(wanted: Wanted, asked: Asked, signal: AbortSignal) {
    const { text, place } = wanted;
    const looks = capitalize(text || "photos");
    const isBetween = wanted.from != null && wanted.to != null;
    const dates = hasDates(wanted) ? `${isBetween ? " from" : ""} ${spellDates(wanted)}` : "";
    const anyDate = { ...wanted, from: null, to: null };
    const anywhere = { ...wanted, place: null };
    const near = place ? ` ${wanted.within ? "near" : "in"} ${shorten(place)}` : "";

    const options: { title: string; wanted: Wanted; asked: Asked }[] = [];
    if (dates) options.push({ title: `${looks}${near}, any date`, wanted: anyDate, asked: { ...asked, dates: ANY } });
    if (place) options.push({
        title: `${looks}${dates}, anywhere`,
        wanted: anywhere,
        asked: { ...asked, place: ANY },
    });
    let rows = await Promise.all(options.map((option) => row(option, signal)));
    if (options.length > 1 && text && !rows.some(Boolean)) {
        const title = `${looks}, anywhere and any date`;
        rows = [await row({ title, wanted: { text }, asked: { ...asked, place: ANY, dates: ANY } }, signal)];
    }
    stopIfAborted(signal);

    const sentence = document.createElement("h2");
    sentence.textContent = `No photos${near}${dates}`;
    const found = rows.filter((row) => row !== undefined);
    const lead = document.createElement("p");
    lead.textContent = found.length ? "These are close:" : "Try describing it in other words.";
    closest.replaceChildren(sentence, lead, ...found);
}

async function row({ title, wanted, asked }: { title: string; wanted: Wanted; asked: Asked }, signal: AbortSignal) {
    const photos = await find(wanted, signal);
    if (!photos.length) return undefined;
    const link = document.createElement("a");
    link.href = addressOf(asked);
    const name = document.createElement("strong");
    name.textContent = title;
    const total = document.createElement("small");
    total.textContent = countPhotos(photos.length);
    link.append(name, total, icon("next"), ...photos.slice(0, 3).map(preview));
    return link;
}

const spellPlace = ({ place, within }: Wanted) =>
    within ? `Within ${Math.round(within)} km of ${shorten(place!)}` : shorten(place!);
const shorten = (place: string) => place.split(",")[0];
const capitalize = (text: string) => text.charAt(0).toLocaleUpperCase() + text.slice(1);

/** Spells dates as whole years or months where they are, like “Dec 2025 – Feb 2026” or “since 2022”. */
function spellDates({ from, to }: Wanted) {
    const start = new Date((from ?? 0) * 1000);
    const end = new Date((to ?? 0) * 1000);
    const bounds = [from != null && start, to != null && end].filter((date) => date !== false);
    const isMonths = bounds.every((date) => date.getUTCDate() === 1);
    const isYears = isMonths && bounds.every((date) => date.getUTCMonth() === 0);
    const format = new Intl.DateTimeFormat(undefined, {
        year: "numeric",
        month: isYears ? undefined : "short",
        day: isMonths ? undefined : "numeric",
        timeZone: "UTC",
    });
    const last = new Date(end.getTime() - 1000);
    if (from == null) return `until ${format.format(last)}`;
    return to == null ? `since ${format.format(start)}` : format.formatRange(start, last);
}
