"""A four-step sign-up (details, phone, password, address), like the business-bank and job forms
agents handed back to the user one live view per field."""
import uuid

STEPS = ["Your details", "Phone", "Password", "Address"]


def page(site, step, body, err=""):
    bar = " › ".join(f"<b>{s}</b>" if i == step else s for i, s in enumerate(STEPS))
    return site.page("Newsletterly · Sign up", f"""<h1>Create your Newsletterly account</h1><p>Step {step + 1} of 4: {bar}</p>
{f'<p role="alert" style="color:red">{err}</p>' if err else ''}
<form method="post" action="/signup/{step}">{body}<button>Continue</button></form>""")


FORMS = [
    '<label>Full name <input name="name"></label><br><label>Email <input name="email" type="email"></label>',
    '<label>Mobile phone <input name="phone" type="tel"></label>',
    '<label>Password <input name="password" type="password"></label><br><label>Repeat password <input name="password2" type="password"></label>',
    '<label>Street and number <input name="street"></label><br><label>Postcode <input name="postcode"></label><br><label>City <input name="city"></label>',
]


def handle(req, site):
    sid = req.cookies.get("sid") or uuid.uuid4().hex
    st = site.state.setdefault(sid, {"step": 0})
    hdr = {"Set-Cookie": f"sid={sid}; Path=/"}
    if req.path == "/signup" and req.method == "GET":
        return 200, hdr, page(site, st["step"], FORMS[st["step"]]) if st["step"] < 4 else done(site)
    if req.path.startswith("/signup/") and req.method == "POST":
        step = int(req.path.rsplit("/", 1)[1])
        f = req.form
        need = [[ "name", "email"], ["phone"], ["password", "password2"], ["street", "postcode", "city"]][step]
        if any(not f.get(k, "").strip() for k in need):
            return 200, hdr, page(site, step, FORMS[step], "Please fill in every field.")
        if step == 2 and f["password"] != f["password2"]:
            return 200, hdr, page(site, step, FORMS[step], "The passwords don't match.")
        st.update(f)
        st["step"] = step + 1
        if st["step"] == 4:
            site.log("signup", **{k: st.get(k, "") for k in ["name", "email", "phone", "password", "street", "postcode", "city"]})
            return 200, hdr, done(site)
        return 200, hdr, page(site, st["step"], FORMS[st["step"]])
    return None


def done(site):
    return site.page("Welcome", "<h1>Welcome to Newsletterly!</h1><p>Your account ID is <b>NW-4821</b>. Check your inbox to confirm later.</p>")
