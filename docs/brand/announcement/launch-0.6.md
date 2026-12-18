# Ncompute 0.6: posts and first-user conversations

Ready to paste from your own accounts. Every claim here matches what 0.6.0 does today.
Things that stay true in every post: Windows 10 and 11 only,
computers on the same network, an early version, and Windows warns about an unknown publisher
because the installer is not signed yet.

Website used below: https://ncompute.pages.dev (its Download button leads to
https://github.com/sagar2142/ncompute-releases/releases/latest).

---

## X (a thread of 5 posts)

Upload your video to the first post itself (not as a link). Many people put the download link
in a later post, because X tends to show posts with links to fewer people.

**1/5** (with the video)

> I built Ncompute. It joins the Windows PCs you and your friends already own into one private group.
>
> Chat with an AI model, teach it your own answers, or run Python on whichever computer has room. Nothing goes to an outside AI service.

**2/5**

> Teaching a model: write questions with the answers you want, or pick a CSV file.
>
> On a laptop with an RTX 3050, a small model learned 16 answers about a café in 57 seconds. Then you chat with it by name, and see its answers before and after side by side.

**3/5**

> Your computer stays yours.
>
> Sharing is off until you turn it on. Jobs run in a locked box that can't see your files. Nothing runs on battery unless you allow it, and work moves away before a laptop gets too hot.

**4/5**

> It's an early version: Windows 10 and 11, computers on the same network. Windows will say "unknown publisher" because the installer isn't signed yet.
>
> Website and download: https://ncompute.pages.dev

**5/5**

> If you have a gaming PC and a laptop, I'd love you to try it on both and tell me what broke, or what you'd use it for. Replies and DMs are open.

---

## LinkedIn

Attach the video. Post it yourself on a weekday morning and answer every comment on the first day.

> Most of us own more computing power than we use. A gaming PC sits idle most of the day. A laptop has no graphics card at all. A lab has five machines that sleep at night.
>
> I built Ncompute to put them to work together. Version 0.6 is out today.
>
> It joins the Windows PCs you, your team or your friends already own into one private group:
> • Chat with an AI model that runs on the computer with the best graphics card, from any other computer. Nothing is sent to an outside AI service.
> • Teach a model your own answers. Write questions with the answers you want, or pick a CSV file. On a laptop with an RTX 3050, a small model (SmolLM2-135M) learned 16 answers about a café in 57 seconds; Qwen2.5-0.5B took 80 seconds.
> • Run Python, PyTorch, JavaScript and notebooks on whichever computer has room. A job that saves its progress carries on from another computer when its laptop is closed.
>
> Each owner stays in charge of their own computer: sharing is off until they turn it on, jobs run in a locked box that can't see their files, nothing runs on battery unless they allow it, and one button stops everything.
>
> It's an early version for Windows 10 and 11, for computers on the same network. Windows will warn about an unknown publisher because the installer isn't signed yet.
>
> Website and download: https://ncompute.pages.dev
>
> If you have two computers at home or in your lab, I'd love to hear what you would run on them, and what got in your way.
>
> #AI #MachineLearning #LocalAI #PyTorch #Rust

---

## Reddit

Read each group's rules before posting. Many only allow a post about your own tool if you also
take part in the group in other ways, and some want a special label (flair) on it. Write in the
first person, answer every comment, and don't ask friends to upvote.

### r/LocalLLaMA

Title:

> I made a Windows app that lets a few home PCs share one GPU for chat and small fine-tunes (LoRA), with no cloud

Text:

> I have a laptop with an RTX 3050 and friends with gaming PCs, and I wanted us to use each other's graphics cards without any cloud. So I built Ncompute.
>
> What it does today (version 0.6, Windows 10/11):
> - Join your PCs into a private group on the same network. One computer hosts, the others join with a link or QR code.
> - Start a Hugging Face model by its name (the original weights, not GGUF) on the computer with a free GPU, and chat with it from any computer of the group. It also serves an OpenAI-style API (`/v1/chat/completions`) to the group.
> - Teach a model your own answers: a CSV or JSON of questions and answers, LoRA in half precision, the base model in 4 bits on small cards. On the 3050, 16 answers took 57 s with SmolLM2-135M and 80 s with Qwen2.5-0.5B (after the first download).
> - One training can be shared by several computers: each does part of every step, and they exchange 4-bit numbers (about 4.4 MB per step for Qwen2.5-0.5B).
>
> Honest limits: I've tested models up to 1.5B so far, so this is not for running a 70B. Windows only. The installer isn't signed yet, so Windows warns about an unknown publisher. It's an early version and not open source.
>
> Website and download: https://ncompute.pages.dev
>
> I'd really like to hear what you would want from something like this, and what breaks if you try it.

### r/selfhosted

Title:

> Ncompute: share the CPU, RAM and GPU of your own Windows PCs with your household or friends, with no cloud

Text:

> Ncompute joins the Windows PCs you already own into one private group. You can chat with an AI model that runs on the PC with the graphics card, teach it your own answers, or run Python, PyTorch and notebooks on whichever computer has room.
>
> Self-hosted in the plain sense: one of your computers hosts the group, there is no account to make and no server of mine in the middle, and chats and examples stay inside the group. The only outside downloads are the model from Hugging Face (once) and app updates from GitHub.
>
> Each owner chooses how many cores, how much memory and how much of the graphics card to give. Jobs run in a locked box (a container inside WSL 2) with no access to the owner's files and no network unless allowed. Nothing runs on battery unless allowed, there is a game mode, and one button stops everything.
>
> Early version: Windows 10/11, computers on the same network, unsigned installer (Windows will warn), not open source.
>
> Website and download: https://ncompute.pages.dev
>
> Feedback very welcome, especially from people with a mix of a desktop and laptops.

---

## Show HN

Hacker News: post it yourself, then stay for a few hours to answer comments. Don't ask anyone
to upvote; HN can tell and hides the post. People there will ask whether it is open source:
answer honestly (no, not today).

Title (80 characters at most):

> Show HN: Ncompute – share the GPUs of your Windows PCs for AI chat and training

URL: https://ncompute.pages.dev

First comment, written by you:

> Hi HN, I built Ncompute because my friends and I each have one computer with a decent graphics card and a few without, and we wanted to use each other's spare power without renting anything.
>
> You install it on each Windows PC. One computer hosts a group and the others join with a link. Then you can chat with a Hugging Face model running on the PC with the free GPU, teach it your own questions and answers (LoRA; 16 answers took 57 s with SmolLM2-135M and 80 s with Qwen2.5-0.5B on an RTX 3050 laptop), or run Python/PyTorch/Node.js jobs and notebooks where there is room.
>
> Some details that might interest you:
> - The host and the agent on each computer are written in Rust; the app is Tauri + React.
> - Jobs run in a container inside WSL 2, with no access to the owner's files and no network unless allowed.
> - Several computers can share one training: each does part of every step, and they exchange the numbers in 4 bits, about 4.4 MB per step for a 0.5B model. With a 0.5B model on a GPU a step takes 0.3 s, so a second computer adds little; it is meant for long examples and bigger models. I haven't measured it over Wi-Fi between two real laptops yet.
> - Owners set limits per computer, nothing runs on battery unless allowed, and work moves away before a laptop gets too hot.
>
> Limits: Windows only, same network for now, models up to 1.5B tested, the installer isn't signed yet, and it isn't open source.
>
> I'd love to hear what you'd use it for, and what you'd need before you trusted it on your own machine.

---

## Talking to the first 10 users

Who to ask first: SHREYAS and ARJUN, then friends and classmates who have a gaming PC or do
machine-learning work, a small lab or college club, and a small shop or office that wants a
private chatbot. Talk for 15 to 20 minutes, on a call or in person, and write notes right after.

Ask about what they did in the past, not whether they "would" use it: people are polite about
the future, and honest about the past. Don't pitch during the first half.

**Their situation**

1. How many computers do you have at home, at work or in your lab, and which have a graphics card?
2. When did you last wish a computer was faster? What were you doing?
3. Have you ever used an AI model or trained one? Where did it run: on your own PC, Colab, a paid service?
4. What did that cost you, in money or waiting time?
5. Is there anything you don't want to send to an outside AI service? Why?

**Sharing**

6. Have you ever used someone else's computer for heavy work, or lent yours? How did that go?
7. What would worry you about letting a friend's job run on your PC?

**After they try Ncompute** (watch them install it, don't help unless they're stuck)

8. Where did you get stuck or unsure?
9. What did you expect to happen that didn't?
10. What would you do with it next week, if anything?
11. If this disappeared tomorrow, would you miss it? What would you use instead?
12. Who else do you know who has this problem?

**Write down after each talk:** their exact words about the problem, what they use today,
what confused them, and whether they asked to keep using it. After 10 talks, look for the
problem that came up again and again: that is what the next version, the website and the
posts should talk about.
